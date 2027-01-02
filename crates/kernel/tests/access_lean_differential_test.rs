#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Rust access rule against its Lean model (B400a).
//!
//! `verification/` holds a Lean model of [`decide_item_access`] and proofs of
//! what it guarantees. Those proofs carry over to the Rust only as far as the
//! two give the same answer, and this test is where that is checked: it starts
//! the model's oracle, `trovato_spec`, once, streams generated facts to it one
//! JSON line at a time, and compares each answer with the Rust function's. It
//! also replays the hand written cases of `tests/fixtures/access_cases.json`
//! and checks the oracle's schema against `verification/schema.txt`.
//!
//! Skipped (each test returns at once, passing) unless `TROVATO_SPEC_BIN`
//! names the oracle, so `cargo test` without Lean still passes. CI's Lean job
//! always sets it:
//!
//! ```sh
//! cd verification && lake build
//! TROVATO_SPEC_BIN=$PWD/.lake/build/bin/trovato_spec PROPTEST_CASES=20000 \
//!   cargo test -p trovato-kernel --test access_lean_differential_test -- --nocapture
//! ```
//!
//! A mismatch prints the facts as JSON: feed that line to `trovato_spec` and
//! to the Rust function to see which is wrong, then change the Rust or the
//! model (and its proofs). See `verification/README.md`.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed, TestCaseError, TestRng, TestRunner};
use serde::Deserialize;
use std::collections::BTreeSet;
use trovato_kernel::access::decide::{
    anonymous_floor_has, holds_site_role, insider_has, role_grants, scope_has,
};
use trovato_kernel::access::{
    AccessDecision, AccessFacts, AccessStep, GroupAccessFacts, GroupRoleFacts, GroupStanding,
    GroupTypeFacts, ItemFacts, Membership, OriginalFacts, PluginVerdict, StageFacts,
    StageVisibilityFact, Standing, ViewerFacts, decide_item_access,
};
use trovato_kernel::auth_scope::{Scope, TokenGrant, effective_rights};
use trovato_kernel::content::kind::{
    COMMENT_CODE, CONTENT_CODE, MEDIA_CODE, MENU_LINK_CODE, PROFILE_CODE, TAG_CODE, TILE_CODE,
    TRANSLATION_CODE,
};
use trovato_kernel::group::{RoleScope, normalize_operation};
use trovato_kernel::models::role::well_known;
use trovato_kernel::permission_model::{
    Kind, Principal, RoleGrants, RoleId, effective_permissions,
};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The oracle, started once per test.
struct Oracle {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Oracle {
    /// `None` when `TROVATO_SPEC_BIN` is not set.
    fn start() -> Option<Self> {
        Self::with_args(&[])
    }

    fn with_args(args: &[&str]) -> Option<Self> {
        let Ok(bin) = std::env::var("TROVATO_SPEC_BIN") else {
            eprintln!("skipped: TROVATO_SPEC_BIN is not set (see verification/README.md)");
            return None;
        };
        let mut child = Command::new(&bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("start the Lean oracle {bin}: {e}"));
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Some(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// The model's answer for `facts`, as the JSON it wrote.
    fn ask(&mut self, facts: &AccessFacts) -> serde_json::Value {
        self.ask_line(&serde_json::to_string(facts).expect("facts serialize"))
    }

    /// The model's answer to one raw input line.
    fn ask_line(&mut self, line: &str) -> serde_json::Value {
        writeln!(self.stdin, "{line}").expect("write to the oracle");
        self.stdin.flush().expect("flush to the oracle");
        let mut answer = String::new();
        self.stdout
            .read_line(&mut answer)
            .expect("read from the oracle");
        assert!(!answer.is_empty(), "the oracle closed its output on {line}");
        serde_json::from_str(&answer)
            .unwrap_or_else(|e| panic!("the oracle wrote {answer:?} for {line}: {e}"))
    }
}

impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `None` when the Rust decision `rust` and the model's answer agree, else a
/// report naming the facts.
fn disagreement(
    facts: &AccessFacts,
    rust: AccessDecision,
    lean: &serde_json::Value,
) -> Option<String> {
    let rust_json = serde_json::to_value(rust).expect("decision serializes");
    (lean != &rust_json).then(|| {
        format!(
            "the Rust rule and the Lean model disagree\n  Rust: {rust_json}\n  Lean: {lean}\n  facts: {}",
            serde_json::to_string(facts).expect("facts serialize")
        )
    })
}

// ---------------------------------------------------------------------------
// The generator
// ---------------------------------------------------------------------------

const OPERATIONS: [&str; 6] = ["view", "update", "edit", "delete", "create", "publish"];
const ITEM_TYPES: [&str; 3] = ["page", "article", "club"];
const SITE_ROLES: [&str; 4] = ["anonymous", "authenticated", "editor", "member"];
const GROUP_ROLE_NAMES: [&str; 3] = ["r1", "r2", "r3"];
const GROUP_PERMISSIONS: [&str; 11] = [
    "view content",
    "view unpublished content",
    "view own unpublished content",
    "update any content",
    "update own content",
    "delete any content",
    "delete own content",
    "view group",
    "view unpublished group",
    "update group",
    "delete group",
];
const GOVERNED: [&str; 4] = ["view", "update", "delete", "edit"];

fn uuid() -> impl Strategy<Value = Uuid> {
    prop_oneof![
        Just(Uuid::nil()),
        Just(Uuid::from_u128(7)),
        Just(Uuid::from_u128(9))
    ]
}

/// The media rule's permissions (BG15 part 4), and one that it does not read.
const MEDIA_PERMISSIONS: [&str; 8] = [
    "access media overview",
    "create media",
    "edit own media",
    "edit any media",
    "delete own media",
    "delete any media",
    "administer media",
    "administer media types",
];

/// The tile rule's permissions (BG15 part 13), and one it does not read.
const TILE_PERMISSIONS: [&str; 3] = [
    "administer site tiles",
    "administer site",
    "administer site menus",
];

/// The profile rule's permissions (BG11 part 14).
const PROFILE_PERMISSIONS: [&str; 2] = ["access user profiles", "administer users"];

/// The comment rule's permissions (BG11 part 8).
const COMMENT_PERMISSIONS: [&str; 6] = [
    "administer comments",
    "post comments",
    "edit own comments",
    "delete own comments",
    "edit any comment",
    "delete any comment",
];

/// The tag rule's permissions (BG11 part 12). The owner's declared permission
/// is not among them: the rule reads it as an item fact.
const TAG_PERMISSIONS: [&str; 4] = [
    "administer categories",
    "create category terms",
    "edit category terms",
    "delete category terms",
];

/// Every site permission step 4, 5 and 6 can read, plus one that grants
/// nothing.
fn site_permissions() -> Vec<String> {
    let mut all = vec![
        "access content".to_string(),
        "bypass group access".to_string(),
        "view own unpublished content".to_string(),
        "administer site".to_string(),
    ];
    all.extend(MEDIA_PERMISSIONS.iter().map(|p| p.to_string()));
    all.extend(COMMENT_PERMISSIONS.iter().map(|p| p.to_string()));
    all.extend(TAG_PERMISSIONS.iter().map(|p| p.to_string()));
    all.push("administer site tiles".to_string());
    all.extend(PROFILE_PERMISSIONS.iter().map(|p| p.to_string()));
    for op in ["view", "update", "edit", "delete", "create"] {
        all.push(format!("{op} any content"));
        all.push(format!("{op} own content"));
        for t in ITEM_TYPES {
            all.push(format!("{op} any {t}"));
            all.push(format!("{op} {t} content"));
            all.push(format!("{op} own {t}"));
        }
    }
    all
}

fn some_of(pool: &[&'static str], max: usize) -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(prop::sample::select(pool.to_vec()), 0..=max)
        .prop_map(|v| v.into_iter().map(str::to_string).collect())
}

/// A viewer whose permissions are drawn without regard to the item and the
/// operation. `facts()`, which sees both, adds one that fits them in a share
/// of draws: one that decides a media create, a comment create or the
/// viewer's own content is otherwise too rare to be reached on every run.
fn viewer() -> impl Strategy<Value = ViewerFacts> {
    let perms = prop::collection::vec(prop::sample::select(site_permissions()), 0..=4);
    (
        uuid(),
        prop::bool::weighted(0.6),
        prop::bool::weighted(0.05),
        prop::bool::weighted(0.05),
        perms,
        prop::bool::weighted(0.5),
        // A quarter of viewers who are not the administrator or the
        // background principal hold `bypass group access` (B480).
        prop::bool::weighted(0.27),
        prop::bool::weighted(0.2),
        some_of(&SITE_ROLES, 2),
        // Drawn apart from the pool, so that a media item and a comment, one
        // item in eight each, are decided by each of their permissions often
        // enough to be compared.
        some_of(&MEDIA_PERMISSIONS, 3),
        some_of(&COMMENT_PERMISSIONS, 3),
        (
            some_of(&TAG_PERMISSIONS, 2),
            some_of(&TILE_PERMISSIONS, 1),
            some_of(&PROFILE_PERMISSIONS, 1),
        ),
    )
        .prop_map(
            |(
                id,
                authenticated,
                admin,
                background,
                mut permissions,
                access,
                bypass,
                own,
                roles,
                media,
                comment,
                (tag, tile, profile),
            )| {
                permissions.extend(media);
                permissions.extend(comment);
                permissions.extend(tag);
                permissions.extend(tile);
                permissions.extend(profile);
                // Common enough to matter, rare enough not to decide everything.
                if access {
                    permissions.push("access content".to_string());
                }
                if bypass {
                    permissions.push("bypass group access".to_string());
                }
                if own {
                    permissions.push("view own unpublished content".to_string());
                }
                ViewerFacts {
                    id,
                    authenticated,
                    admin,
                    background,
                    permissions,
                    site_roles: roles,
                }
            },
        )
}

/// The permissions a menu link names: a single site's and a hosted site's.
const MENU_PERMISSIONS: [&str; 2] = ["administer menus", "administer site menus"];

/// The operations the menu link rule knows, the view most of all.
const LINK_OPERATIONS: [&str; 6] = ["view", "view", "create", "edit", "update", "delete"];

/// What the viewer may do with a translation's original, none for one that
/// could not be read: read by the translation rule alone.
fn original() -> impl Strategy<Value = Option<OriginalFacts>> {
    prop::option::weighted(
        0.95,
        (
            prop::bool::weighted(0.7),
            prop::bool::weighted(0.7),
            prop::bool::weighted(0.3),
            prop::bool::weighted(0.5),
        )
            .prop_map(|(content, viewable, editable, deletable)| OriginalFacts {
                content,
                viewable,
                editable,
                deletable,
            }),
    )
}

fn item() -> impl Strategy<Value = ItemFacts> {
    (
        uuid(),
        prop::sample::select(ITEM_TYPES.to_vec()),
        uuid(),
        prop::bool::weighted(0.5),
        // Content most draws; media (decided by the media rule), a comment (by
        // the comment rule) and a tag (by the tag rule) one in eleven each, a
        // menu link (by the menu link rule) and a translation (by the
        // translation rule) one in thirteen each, a profile (by the profile
        // rule) one in seventeen and a tile (by the tile rule)
        // one in twenty seven, which `facts()` gives an operation and a
        // permission of their rule in four draws of ten;
        // otherwise a registered kind or any other code, which the Kind step
        // denies alike.
        prop_oneof![
            32 => Just(0_i16),
            5 => Just(5_i16),
            5 => Just(1_i16),
            5 => Just(2_i16),
            4 => Just(7_i16),
            2 => Just(6_i16),
            4 => Just(8_i16),
            4 => Just(4_i16),
            1 => 2_i16..=4,
            1 => any::<i16>(),
        ],
        // Used by an item the viewer may view: read by the media rule alone;
        // and the account is active: read by the profile rule alone.
        (prop::bool::weighted(0.3), prop::bool::weighted(0.7)),
        // The item it is on is one the viewer may view: read by the comment
        // rule alone.
        prop::bool::weighted(0.7),
        // Its category is owned, and the viewer holds the owner's declared
        // permission: read by the tag rule alone.
        (prop::bool::weighted(0.5), prop::bool::weighted(0.3)),
        // The permission a menu link names, none for one of another site, and
        // whether the viewer may follow it: read by the menu link rule alone.
        (
            prop::option::weighted(
                0.9,
                prop::sample::select(MENU_PERMISSIONS.to_vec()).prop_map(str::to_string),
            ),
            prop::bool::weighted(0.7),
            original(),
        ),
        // The permission that opens the tile screens here, none for a tile of
        // another site: read by the tile rule alone.
        prop::option::weighted(
            0.9,
            prop::sample::select(TILE_PERMISSIONS[..2].to_vec()).prop_map(str::to_string),
        ),
    )
        .prop_map(
            |(
                id,
                t,
                author_id,
                published,
                kind,
                (used_by_viewable, account_active),
                host_viewable,
                (tag_owned, owner_permission),
                (menu_permission, target_viewable, original),
                tile_permission,
            )| ItemFacts {
                id,
                item_type: t.to_string(),
                author_id,
                published,
                kind,
                used_by_viewable,
                host_viewable,
                tag_owned,
                owner_permission,
                menu_permission,
                target_viewable,
                original,
                tile_permission,
                account_active,
            },
        )
}

fn stage() -> impl Strategy<Value = StageFacts> {
    let visibility = prop_oneof![
        3 => Just(StageVisibilityFact::Public),
        2 => Just(StageVisibilityFact::Accessible),
        4 => Just(StageVisibilityFact::Internal),
    ];
    prop_oneof![
        1 => Just(StageFacts::Missing),
        1 => Just(StageFacts::OfAnotherSite),
        12 => (prop::sample::select(vec!["live", "draft", "review"]), visibility).prop_map(
            |(name, visibility)| StageFacts::Found {
                machine_name: name.to_string(),
                visibility,
            }
        ),
    ]
}

fn scope() -> impl Strategy<Value = RoleScope> {
    prop_oneof![
        Just(RoleScope::Outsider),
        Just(RoleScope::Insider),
        Just(RoleScope::Individual)
    ]
}

fn group_role() -> impl Strategy<Value = GroupRoleFacts> {
    (
        prop::sample::select(GROUP_ROLE_NAMES.to_vec()),
        scope(),
        some_of(&SITE_ROLES[..3], 2),
        prop::bool::weighted(0.1),
        some_of(&GROUP_PERMISSIONS, 3),
    )
        .prop_map(
            |(name, scope, site_roles, admin, permissions)| GroupRoleFacts {
                name: name.to_string(),
                scope,
                site_roles,
                admin,
                permissions,
            },
        )
}

/// The outsider role a public type maps from `anonymous user` (B485a): it
/// grants at least one group permission, so a signed in viewer or a member
/// of such a type reaches the anonymous floor.
fn anonymous_outsider_role() -> impl Strategy<Value = GroupRoleFacts> {
    (
        prop::sample::select(vec![vec!["anonymous"], vec!["anonymous", "editor"]]),
        // Weighted to the permissions the clauses read, view most of all.
        prop::collection::vec(
            prop::sample::select(vec![
                "view content",
                "view content",
                "view content",
                "view group",
                "view group",
                "view unpublished content",
                "view unpublished group",
                "update any content",
                "update group",
                "delete any content",
                "delete group",
            ]),
            2..=5,
        ),
    )
        .prop_map(|(site_roles, permissions)| GroupRoleFacts {
            name: "public".to_string(),
            scope: RoleScope::Outsider,
            site_roles: site_roles.into_iter().map(str::to_string).collect(),
            admin: false,
            permissions: permissions.into_iter().map(str::to_string).collect(),
        })
}

fn group_type() -> impl Strategy<Value = GroupTypeFacts> {
    (
        prop::sample::select(vec!["club", "team"]),
        prop::bool::weighted(0.5),
        some_of(&GOVERNED, 3),
        prop::collection::vec(group_role(), 0..=3),
        // Biased so the anonymous floor is reached in a quarter of cases
        // or more (B485a).
        prop::option::weighted(0.6, anonymous_outsider_role()),
    )
        .prop_map(|(name, private, mut governs, mut roles, public)| {
            // A type with an anonymous outsider role governs `view`, as a
            // public trip type does, so the floor is read by the decision.
            if public.is_some() && !governs.iter().any(|g| g == "view") {
                governs.push("view".to_string());
            }
            roles.extend(public);
            GroupTypeFacts {
                machine_name: name.to_string(),
                private,
                governs,
                roles,
            }
        })
}

fn standing() -> impl Strategy<Value = Standing> {
    let membership = prop_oneof![
        Just(Membership::NotMember),
        Just(Membership::Pending),
        Just(Membership::Invited),
        Just(Membership::Active),
    ];
    (membership, some_of(&GROUP_ROLE_NAMES, 2))
        .prop_map(|(membership, roles)| Standing { membership, roles })
}

fn groups() -> impl Strategy<Value = GroupAccessFacts> {
    let read = (
        prop::option::weighted(0.2, group_type()),
        standing(),
        prop::bool::weighted(0.75),
        prop::collection::vec(
            (group_type(), standing()).prop_map(|(group_type, standing)| GroupStanding {
                group_type,
                standing,
            }),
            0..=3,
        ),
    )
        .prop_map(|(own_type, own_standing, listed_as_content, groups)| {
            GroupAccessFacts::Read {
                own_type,
                own_standing,
                listed_as_content,
                groups,
            }
        });
    prop_oneof![1 => Just(GroupAccessFacts::Unreadable), 9 => read]
}

fn plugins() -> impl Strategy<Value = Vec<PluginVerdict>> {
    // Deny weighted so that a plugin Deny appears in about 40% of cases.
    let verdict = prop_oneof![
        1 => Just(PluginVerdict::Grant),
        1 => Just(PluginVerdict::GrantUnpublished),
        2 => Just(PluginVerdict::Deny),
        1 => Just(PluginVerdict::Neutral),
    ];
    prop::collection::vec(verdict, 0..=3)
}

/// An operation and a media permission that decides it on a media item, for
/// the share of media items `facts()` gives a fitting permission: each media
/// step that allows by a permission, `MediaCreate` included, is then expected
/// about a hundred times or more in 20,000 cases. `MediaUsedBy`, which no
/// permission decides and which any fitting view permission comes before, is
/// left to the unfitted draws. `edit own media` and `delete own media` decide
/// only for the item's author.
const MEDIA_FITS: [(&str, &str); 10] = [
    ("view", "administer media"),
    ("view", "access media overview"),
    ("view", "edit any media"),
    ("create", "create media"),
    ("create", "create media"),
    ("create", "administer media"),
    ("update", "edit any media"),
    ("edit", "edit own media"),
    ("delete", "delete any media"),
    ("delete", "delete own media"),
];

/// An operation and a comment permission that decides it on a comment item,
/// as [`MEDIA_FITS`]. A comment create also needs no plugin to answer Deny or
/// Grant, which leaves about two cases in five, as does every other
/// operation but view, so the pairs lean to create and to the any
/// permissions. `edit own comments` and `delete own comments` decide only for the
/// comment's author.
const COMMENT_FITS: [(&str, &str); 10] = [
    ("create", "post comments"),
    ("create", "post comments"),
    ("create", "post comments"),
    ("update", "edit any comment"),
    ("edit", "edit any comment"),
    ("delete", "delete any comment"),
    ("view", "administer comments"),
    ("edit", "edit own comments"),
    ("delete", "delete own comments"),
    ("delete", "administer comments"),
];

/// An operation and a tag permission that decides it on a tag item, as
/// [`MEDIA_FITS`]: the term permissions decide on a site wide category alone,
/// `administer categories` on any.
const TAG_FITS: [(&str, &str); 6] = [
    ("create", "create category terms"),
    ("update", "edit category terms"),
    ("edit", "edit category terms"),
    ("delete", "delete category terms"),
    ("view", "administer categories"),
    ("delete", "administer categories"),
];

/// An operation and a tile permission that decides it on a tile item (BG15
/// part 13), as [`MEDIA_FITS`].
const TILE_FITS: [(&str, &str); 5] = [
    ("view", "administer site tiles"),
    ("create", "administer site tiles"),
    ("update", "administer site"),
    ("edit", "administer site tiles"),
    ("delete", "administer site"),
];

/// An operation and a permission that decides it on a profile (BG11 part 14),
/// as [`MEDIA_FITS`]: `access user profiles` on an active account's alone.
const PROFILE_FITS: [(&str, &str); 5] = [
    ("view", "access user profiles"),
    ("view", "access user profiles"),
    ("view", "administer users"),
    ("edit", "administer users"),
    ("delete", "administer users"),
];

fn facts() -> impl Strategy<Value = AccessFacts> {
    (
        prop_oneof![
            4 => Just("view"),
            3 => prop::sample::select(OPERATIONS.to_vec()),
        ],
        viewer(),
        item(),
        stage(),
        groups(),
        plugins(),
        prop::bool::weighted(0.3),
        // A group item listed in a group governing the operation (B480): a
        // third of draws, so a quarter of cases once the Unreadable facts and
        // the operations no group governs are left out.
        prop::bool::weighted(0.33),
        (group_type(), group_type(), standing()),
        // A permission that fits the operation and the item (B575bl): drawn
        // independently, the permissions that decide a media or comment
        // create or an author's own content are too rare to reach every run.
        (prop::bool::weighted(0.4), any::<prop::sample::Index>()),
    )
        .prop_map(
            |(op, mut viewer, mut item, stage, mut groups, plugins, own, nested, extra, fit)| {
                let mut op = op;
                // The viewer's own item, more often than three ids would give.
                if own {
                    item.author_id = viewer.id;
                }
                // In four draws of ten, a media item, a comment, a menu link, a tile, a profile or a translation comes with
                // an operation and a permission of its rule that decides it,
                // and the viewer's own content item with a permission that
                // grants the operation on their own items: `view own
                // unpublished content` for a view of an unpublished one,
                // `{op} own content` or `{op} own {type}` otherwise. The
                // other six are left as drawn, so every other combination is
                // still generated.
                let (fitting, pick) = fit;
                if fitting && item.kind == MEDIA_CODE {
                    let (fit_op, permission) = *pick.get(&MEDIA_FITS);
                    op = fit_op;
                    viewer.permissions.push(permission.to_string());
                } else if fitting && item.kind == COMMENT_CODE {
                    let (fit_op, permission) = *pick.get(&COMMENT_FITS);
                    op = fit_op;
                    viewer.permissions.push(permission.to_string());
                } else if fitting && item.kind == TAG_CODE {
                    let (fit_op, permission) = *pick.get(&TAG_FITS);
                    op = fit_op;
                    viewer.permissions.push(permission.to_string());
                } else if fitting && item.kind == MENU_LINK_CODE {
                    op = LINK_OPERATIONS[pick.index(LINK_OPERATIONS.len())];
                    viewer
                        .permissions
                        .push(MENU_PERMISSIONS[pick.index(2)].to_string());
                } else if fitting && item.kind == TILE_CODE {
                    let (fit_op, permission) = *pick.get(&TILE_FITS);
                    op = fit_op;
                    item.tile_permission = Some(permission.to_string());
                    viewer.permissions.push(permission.to_string());
                } else if fitting && item.kind == PROFILE_CODE {
                    let (fit_op, permission) = *pick.get(&PROFILE_FITS);
                    op = fit_op;
                    viewer.permissions.push(permission.to_string());
                } else if fitting && item.kind == TRANSLATION_CODE {
                    op = LINK_OPERATIONS[pick.index(LINK_OPERATIONS.len())];
                    viewer.permissions.push("translate content".to_string());
                } else if fitting && item.kind == CONTENT_CODE && own {
                    let permission = if op == "view" && !item.published {
                        "view own unpublished content".to_string()
                    } else if pick.index(2) == 0 {
                        format!("{op} own content")
                    } else {
                        format!("{op} own {}", item.item_type)
                    };
                    viewer.permissions.push(permission);
                }
                if nested
                    && let GroupAccessFacts::Read {
                        own_type,
                        listed_as_content,
                        groups: enclosing,
                        ..
                    } = &mut groups
                {
                    let (own, mut outer, standing) = extra;
                    if own_type.is_none() {
                        *own_type = Some(own);
                    }
                    *listed_as_content = true;
                    if let Some(gop) = normalize_operation(op)
                        && !outer.governs.iter().any(|g| g == gop)
                    {
                        outer.governs.push(gop.to_string());
                    }
                    enclosing.push(GroupStanding {
                        group_type: outer,
                        standing,
                    });
                }
                AccessFacts {
                    operation: op.to_string(),
                    viewer,
                    item,
                    stage,
                    groups,
                    plugins,
                }
            },
        )
}

// ---------------------------------------------------------------------------
// What the generated cases covered
// ---------------------------------------------------------------------------

/// How often each step decided, by its position in `EVERY_STEP`. The standard
/// library has a default for arrays of at most 32.
struct StepCounts([u64; EVERY_STEP.len()]);

impl Default for StepCounts {
    fn default() -> Self {
        Self([0; EVERY_STEP.len()])
    }
}

#[derive(Default)]
struct Counts {
    cases: u64,
    steps: StepCounts,
    private_group: u64,
    internal_stage: u64,
    plugin_deny: u64,
    unpublished: u64,
    /// A group item listed in a group whose type governs the operation.
    nested_group_item: u64,
    /// A viewer holding `bypass group access`, neither the administrator
    /// nor the background principal.
    bypass_viewer: u64,
    /// The anonymous floor reached (B485a): a signed in viewer or an active
    /// member of a group whose type is not private and has an outsider role
    /// mapped from `anonymous user` granting a group permission.
    floor_reached: u64,
    /// The floor decides a scope check the decision itself makes: the
    /// decision reaches group rules, and for a group whose type governs the
    /// operation, one of the permissions its clauses read for this item (the
    /// group clauses for the item's own type, the content clauses for the
    /// groups it is listed in) is held only through the floor.
    floor_decides: u64,
}

/// The permissions the rule's clauses read for `op` (normalized) on an item
/// that is `published` and, when `own`, authored by the signed in viewer:
/// the group clauses for a group item's own type (`group`), the content
/// clauses otherwise. Written out from `content_clauses` and `group_clauses`
/// in `decide.rs`, which are not public.
fn clause_permissions(op: &str, published: bool, own: bool, group: bool) -> Vec<&'static str> {
    match (op, group) {
        ("view", false) if published => vec!["view content"],
        ("view", false) if own => vec!["view unpublished content", "view own unpublished content"],
        ("view", false) => vec!["view unpublished content"],
        ("view", true) if published => vec!["view group"],
        ("view", true) => vec!["view unpublished group"],
        ("update", false) if own => vec!["update any content", "update own content"],
        ("update", false) => vec!["update any content"],
        ("update", true) => vec!["update group"],
        ("delete", false) if own => vec!["delete any content", "delete own content"],
        ("delete", false) => vec!["delete any content"],
        ("delete", true) => vec!["delete group"],
        _ => Vec::new(),
    }
}

/// The scope check with the anonymous floor taken out, written out here
/// from the public helpers, so the count of cases the floor decides is
/// read from the rule itself.
fn scope_without_floor(
    t: &GroupTypeFacts,
    viewer: &ViewerFacts,
    standing: &Standing,
    permission: &str,
) -> bool {
    if standing.membership != Membership::Active {
        return !t.private
            && t.roles.iter().any(|r| {
                r.scope == RoleScope::Outsider
                    && r.site_roles.iter().any(|s| holds_site_role(viewer, s))
                    && role_grants(r, permission)
            });
    }
    insider_has(t, viewer, permission)
        || standing.roles.iter().any(|name| {
            t.roles
                .iter()
                .find(|r| r.name == *name)
                .is_some_and(|r| r.scope == RoleScope::Individual && role_grants(r, permission))
        })
}

impl Counts {
    fn add(&mut self, facts: &AccessFacts, decision: AccessDecision) {
        self.cases += 1;
        self.steps.0[step_index(decision.step)] += 1;
        if let GroupAccessFacts::Read {
            own_type, groups, ..
        } = &facts.groups
            && (own_type.as_ref().is_some_and(|t| t.private)
                || groups.iter().any(|g| g.group_type.private))
        {
            self.private_group += 1;
        }
        if matches!(
            facts.stage,
            StageFacts::Found {
                visibility: StageVisibilityFact::Internal,
                ..
            }
        ) {
            self.internal_stage += 1;
        }
        if facts.plugins.contains(&PluginVerdict::Deny) {
            self.plugin_deny += 1;
        }
        if !facts.item.published {
            self.unpublished += 1;
        }
        if let GroupAccessFacts::Read {
            own_type: Some(_),
            listed_as_content: true,
            groups,
            ..
        } = &facts.groups
            && normalize_operation(&facts.operation).is_some_and(|op| {
                groups
                    .iter()
                    .any(|g| g.group_type.governs.iter().any(|x| x == op))
            })
        {
            self.nested_group_item += 1;
        }
        if !facts.viewer.admin
            && !facts.viewer.background
            && facts
                .viewer
                .permissions
                .iter()
                .any(|p| p == "bypass group access")
        {
            self.bypass_viewer += 1;
        }
        if let GroupAccessFacts::Read {
            own_type,
            own_standing,
            groups,
            ..
        } = &facts.groups
        {
            let standings: Vec<(&GroupTypeFacts, &Standing)> = own_type
                .iter()
                .map(|t| (t, own_standing))
                .chain(groups.iter().map(|g| (&g.group_type, &g.standing)))
                .collect();
            let viewer = &facts.viewer;
            if standings.iter().any(|(t, s)| {
                (viewer.authenticated || s.membership == Membership::Active)
                    && GROUP_PERMISSIONS.iter().any(|p| anonymous_floor_has(t, p))
            }) {
                self.floor_reached += 1;
            }
        }
        if let (
            GroupAccessFacts::Read {
                own_type,
                own_standing,
                listed_as_content,
                groups,
            },
            Some(op),
        ) = (&facts.groups, normalize_operation(&facts.operation))
            && !matches!(
                decision.step,
                AccessStep::Bypass
                    | AccessStep::KindDeny
                    | AccessStep::StageMissing
                    | AccessStep::InternalStageAnonymous
            )
        {
            let viewer = &facts.viewer;
            let own = viewer.authenticated && facts.item.author_id == viewer.id;
            let published = facts.item.published;
            let mut read: Vec<(&GroupTypeFacts, &Standing, bool)> =
                own_type.iter().map(|t| (t, own_standing, true)).collect();
            if *listed_as_content {
                read.extend(groups.iter().map(|g| (&g.group_type, &g.standing, false)));
            }
            if read.iter().any(|(t, s, group)| {
                t.governs.iter().any(|g| g == op)
                    && clause_permissions(op, published, own, *group)
                        .into_iter()
                        .any(|p| {
                            scope_has(t, viewer, s, p) && !scope_without_floor(t, viewer, s, p)
                        })
            }) {
                self.floor_decides += 1;
            }
        }
    }
}

/// Every `AccessStep`. Listed once: the same list makes the exhaustive match
/// in `step_index`, so a new variant fails to compile until it is listed.
macro_rules! steps {
    ($($v:ident),* $(,)?) => {
        const EVERY_STEP: &[AccessStep] = &[$(AccessStep::$v),*];

        /// The step's position in `EVERY_STEP`.
        fn step_index(step: AccessStep) -> usize {
            let mut i = 0;
            $(
                if matches!(step, AccessStep::$v) {
                    return i;
                }
                i += 1;
            )*
            // Unreachable for a listed variant; the match below makes an
            // unlisted one a compile error.
            match step {
                $(AccessStep::$v)|* => unreachable!("{i}"),
            }
        }
    };
}
steps!(
    Bypass,
    KindDeny,
    StageMissing,
    InternalStageAnonymous,
    GroupUnreadable,
    GroupAllow,
    GroupDeny,
    PublishedFastPath,
    PluginDeny,
    PluginGrant,
    RoleAny,
    RoleOwn,
    RoleOwnUnpublished,
    NoGrant,
    MediaAdminister,
    MediaAny,
    MediaOwn,
    MediaUsedBy,
    MediaCreate,
    MediaDeny,
    CommentPublished,
    CommentOwn,
    CommentAdminister,
    CommentAny,
    CommentCreate,
    CommentPluginGrant,
    CommentPluginDeny,
    CommentDeny,
    TagSiteWide,
    TagAdminister,
    TagTermPermission,
    TagOwnerPermission,
    TagOwnerGrant,
    TagOwnerDeny,
    TagDeny,
    LinkAdminister,
    LinkFollow,
    LinkDeny,
    TileAdminister,
    TileDeny,
    TranslationPublished,
    TranslationEdit,
    TranslationTranslate,
    TranslationDelete,
    TranslationDeny,
    ProfileOwn,
    ProfileAdminister,
    ProfileView,
    ProfileDeny,
);

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

#[test]
fn the_lean_echo_preserves_serde_facts() {
    let started = std::time::Instant::now();
    let Some(oracle) = Oracle::with_args(&["--echo"]) else {
        return;
    };
    let oracle = RefCell::new(oracle);
    let config = Config {
        failure_persistence: None,
        ..Config::default()
    };
    TestRunner::new(config)
        .run(&facts(), |facts| {
            let expected = serde_json::to_value(&facts).expect("facts serialize");
            prop_assert_eq!(oracle.borrow_mut().ask(&facts), expected);
            Ok(())
        })
        .expect("Lean echoes the serde fields");
    println!("serde echo property: {:?}", started.elapsed());
}

#[test]
fn the_rust_rule_and_the_lean_model_agree_on_generated_facts() {
    let Some(oracle) = Oracle::start() else {
        return;
    };
    let oracle = RefCell::new(oracle);
    let counts = RefCell::new(Counts::default());
    // PROPTEST_CASES sets the number of cases (256 when unset). The seed is
    // random on each run unless PROPTEST_RNG_SEED sets it; it is drawn here
    // so it can be printed, and a failure is repeated by running again with
    // the line below.
    let mut config = Config {
        failure_persistence: None,
        ..Config::default()
    };
    let seed = match config.rng_seed {
        RngSeed::Fixed(seed) => seed,
        RngSeed::Random => rand::random(),
    };
    config.rng_seed = RngSeed::Fixed(seed);
    let cases = config.cases;
    let repeat = format!("repeat this run with PROPTEST_RNG_SEED={seed} PROPTEST_CASES={cases}");
    println!("{repeat}");
    let mut runner = TestRunner::new(config);
    let result = runner.run(&facts(), |facts| {
        let lean = oracle.borrow_mut().ask(&facts);
        let rust = decide_item_access(&facts);
        counts.borrow_mut().add(&facts, rust);
        match disagreement(&facts, rust, &lean) {
            None => Ok(()),
            Some(report) => Err(TestCaseError::fail(report)),
        }
    });
    if let Err(e) = result {
        panic!("{e}\n{repeat}");
    }

    let counts = counts.into_inner();
    let pct = |n: u64| 100.0 * n as f64 / counts.cases as f64;
    println!(
        "{} generated cases ({cases} asked for), each answered alike by Rust and Lean",
        counts.cases
    );
    println!("cases per deciding step:");
    for &step in EVERY_STEP {
        let n = counts.steps.0[step_index(step)];
        println!("  {:<24} {n:>9}  {:>5.1}%", format!("{step:?}"), pct(n));
    }
    println!("cases with:");
    for (what, n) in [
        ("a private group type", counts.private_group),
        ("an Internal stage", counts.internal_stage),
        ("a plugin Deny", counts.plugin_deny),
        ("an unpublished item", counts.unpublished),
    ] {
        println!("  {what:<24} {n:>9}  {:>5.1}%", pct(n));
        // Each is generated in about 40% of cases or more: below 25% in a
        // thousand cases is not chance but a generator that stopped making it.
        assert!(
            counts.cases < 1000 || pct(n) >= 25.0,
            "the generator should give {what} in a quarter of cases, not {:.1}%; {repeat}",
            pct(n)
        );
    }
    for (what, n) in [
        (
            "a group item in a governing group",
            counts.nested_group_item,
        ),
        ("a bypass group access viewer", counts.bypass_viewer),
        ("the anonymous floor reached", counts.floor_reached),
    ] {
        println!("  {what:<24} {n:>9}  {:>5.1}%", pct(n));
        // Each is biased to a quarter of cases or more (B480).
        assert!(
            counts.cases < 1000 || pct(n) >= 20.0,
            "the generator should give {what} in a quarter of cases, not {:.1}%; {repeat}",
            pct(n)
        );
    }
    // The floor deciding a scope check the decision reads needs the decision
    // to reach group rules, a type governing the operation and no other role
    // of the viewer granting the permission: biased to about 6% (B485a), so
    // a thousand cases expect about 60 and a run of 20,000 about 1,200.
    let n = counts.floor_decides;
    println!(
        "  {:<24} {n:>9}  {:>5.1}%",
        "the anonymous floor deciding",
        pct(n)
    );
    assert!(
        counts.cases < 1000 || pct(n) >= 4.0,
        "the generator should give the anonymous floor deciding in about 6% of cases, not {:.1}%; {repeat}",
        pct(n)
    );
    // Every step is reached once the run is big enough to expect it. Over
    // fifty runs of 20,000 (B575bl) the rarest, MediaUsedBy, decided 64
    // cases on average and never fewer than 51; RoleOwnUnpublished, CommentAny
    // and CommentCreate averaged 77, 79 and 93. A step expected 64 times
    // misses a run by chance fewer than once in 10^27 (e^-64), so a miss is a
    // generator or a rule that stopped reaching the step. Without the
    // fitting permissions of `facts()` CommentCreate averaged 12 and
    // MediaCreate 20, and before the media and comment permissions were drawn
    // apart from the pool MediaCreate averaged 4.2, so a run missed it about
    // once in 70 (e^-4.2).
    if counts.cases >= 20_000 {
        for &step in EVERY_STEP {
            assert!(
                counts.steps.0[step_index(step)] > 0,
                "no generated case was decided by {step:?}; {repeat}"
            );
        }
    }
}

#[derive(Deserialize)]
struct Case {
    name: String,
    facts: AccessFacts,
    expected: AccessDecision,
}

#[test]
fn the_lean_model_gives_every_hand_written_case_its_expected_answer() {
    let Some(mut oracle) = Oracle::start() else {
        return;
    };
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/access_cases.json"
    );
    let text = std::fs::read_to_string(path).expect("read the access cases");
    let cases: Vec<Case> = serde_json::from_str(&text).expect("the cases parse");
    assert!(!cases.is_empty());
    let mut wrong = Vec::new();
    for case in &cases {
        let lean = oracle.ask(&case.facts);
        let expected = serde_json::to_value(case.expected).expect("serializes");
        if lean != expected {
            wrong.push(format!("{}: expected {expected}, Lean {lean}", case.name));
        }
        if let Some(report) = disagreement(&case.facts, decide_item_access(&case.facts), &lean) {
            wrong.push(format!("{}: {report}", case.name));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    println!(
        "{} hand written cases, each answered as expected by Lean",
        cases.len()
    );
}

#[test]
fn the_lean_oracle_prints_the_checked_in_schema() {
    let Ok(bin) = std::env::var("TROVATO_SPEC_BIN") else {
        eprintln!("skipped: TROVATO_SPEC_BIN is not set");
        return;
    };
    let out = Command::new(&bin)
        .arg("--schema")
        .output()
        .expect("run trovato_spec --schema");
    assert!(out.status.success(), "trovato_spec --schema failed");
    let printed = String::from_utf8(out.stdout).expect("UTF-8");
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../verification/schema.txt");
    let file = std::fs::read_to_string(path).expect("read verification/schema.txt");
    assert_eq!(
        printed, file,
        "verification/schema.txt is not what the Lean model prints; regenerate it with \
         `cd verification && lake exe trovato_spec --schema > schema.txt`"
    );
}

/// Facts the decision of which turns on the author's id: a signed in viewer
/// holding only `view own unpublished content`, viewing an unpublished item
/// whose `author_id` is spelled `author`.
fn own_unpublished_line(author: &str) -> String {
    let viewer = Uuid::from_u128(0xA7);
    let facts = AccessFacts {
        operation: "view".to_string(),
        viewer: ViewerFacts {
            id: viewer,
            authenticated: true,
            admin: false,
            background: false,
            permissions: vec!["view own unpublished content".to_string()],
            site_roles: vec![],
        },
        item: ItemFacts {
            id: Uuid::from_u128(1),
            item_type: "page".to_string(),
            author_id: viewer,
            published: false,
            kind: 0,
            used_by_viewable: false,
            host_viewable: false,
            tag_owned: false,
            owner_permission: false,
            menu_permission: None,
            target_viewable: false,
            original: None,
            tile_permission: None,
            account_active: false,
        },
        stage: StageFacts::live(),
        groups: GroupAccessFacts::none(),
        plugins: vec![],
    };
    let mut value = serde_json::to_value(&facts).expect("facts serialize");
    value["item"]["author_id"] = serde_json::Value::String(author.to_string());
    value.to_string()
}

#[test]
fn the_lean_model_reads_every_uuid_spelling_the_rust_reads() {
    let Some(mut oracle) = Oracle::start() else {
        return;
    };
    let id = Uuid::from_u128(0xA7);
    let hyphenated = id.hyphenated().to_string();
    for spelling in [
        hyphenated.clone(),
        hyphenated.to_uppercase(),
        id.simple().to_string(),
        id.simple().to_string().to_uppercase(),
        id.braced().to_string(),
        id.urn().to_string(),
        // Another id: not the viewer's item.
        Uuid::from_u128(0xA8)
            .hyphenated()
            .to_string()
            .to_uppercase(),
    ] {
        let line = own_unpublished_line(&spelling);
        let facts: AccessFacts = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("Rust reads the id {spelling}: {e}"));
        let rust = decide_item_access(&facts);
        assert_eq!(
            rust.allowed,
            facts.item.author_id == id,
            "{spelling}: the Rust rule sees the viewer's own item exactly when the ids match"
        );
        let lean = oracle.ask_line(&line);
        let rust_json = serde_json::to_value(rust).expect("serializes");
        assert_eq!(
            lean, rust_json,
            "the author id spelled {spelling}: Rust {rust_json}, Lean {lean}"
        );
    }
}

#[test]
fn a_blank_line_gets_an_error_answer_and_the_stream_stays_in_step() {
    let Some(mut oracle) = Oracle::start() else {
        return;
    };
    for blank in ["", "   ", "\t"] {
        let answer = oracle.ask_line(blank);
        assert!(
            answer.get("error").is_some(),
            "a blank line {blank:?} is answered with an error, not {answer}"
        );
    }
    let line = own_unpublished_line(&Uuid::from_u128(0xA7).to_string());
    assert_eq!(
        oracle.ask_line(&line),
        serde_json::json!({"allowed": true, "step": "role_own_unpublished"}),
        "the answer after the blank lines is the next line's"
    );
}

#[test]
fn the_lean_decoder_assigns_each_serde_field() {
    let started = std::time::Instant::now();
    let Ok(bin) = std::env::var("TROVATO_SPEC_BIN") else {
        return;
    };
    let fixture_bin = std::path::Path::new(&bin).with_file_name("decode_fixture");
    let mut child = Command::new(fixture_bin)
        .stdin(Stdio::piped())
        .spawn()
        .expect("start the direct decode test");
    let mut input = child.stdin.take().expect("fixture input");
    let memberships = [
        Membership::NotMember,
        Membership::Pending,
        Membership::Invited,
        Membership::Active,
    ];
    for (i, &step) in EVERY_STEP.iter().enumerate() {
        let own_type = GroupTypeFacts {
            machine_name: "own type".into(),
            private: i == 4,
            governs: vec!["own operation".into()],
            roles: vec![GroupRoleFacts {
                name: "role name".into(),
                scope: [
                    RoleScope::Outsider,
                    RoleScope::Insider,
                    RoleScope::Individual,
                ][i % 3],
                site_roles: vec!["mapped role".into()],
                admin: i == 5,
                permissions: vec!["role permission".into()],
            }],
        };
        let facts = AccessFacts {
            operation: "operation".into(),
            viewer: ViewerFacts {
                id: Uuid::from_u128(1),
                authenticated: i == 0,
                admin: i == 1,
                background: i == 2,
                permissions: vec!["viewer permission".into()],
                site_roles: vec!["viewer role".into()],
            },
            item: ItemFacts {
                id: Uuid::from_u128(2),
                author_id: Uuid::from_u128(3),
                published: i == 3,
                item_type: "item type".into(),
                kind: i16::try_from(i).expect("a small index"),
                used_by_viewable: i == 9,
                host_viewable: i == 10,
                tag_owned: i == 13,
                owner_permission: i == 14,
                menu_permission: (i == 15).then(|| "menu permission".to_string()),
                target_viewable: i == 16,
                original: (17..=20).contains(&i).then_some(OriginalFacts {
                    content: i == 17,
                    viewable: i == 18,
                    editable: i == 19,
                    deletable: i == 20,
                }),
                tile_permission: (i == 21).then(|| "tile permission".to_string()),
                account_active: i == 22,
            },
            stage: if i == 12 {
                StageFacts::Missing
            } else {
                StageFacts::Found {
                    machine_name: "stage name".into(),
                    visibility: [
                        StageVisibilityFact::Public,
                        StageVisibilityFact::Accessible,
                        StageVisibilityFact::Internal,
                    ][i % 3],
                }
            },
            groups: if i == 12 {
                GroupAccessFacts::Unreadable
            } else {
                GroupAccessFacts::Read {
                    own_type: (i != 11).then_some(own_type),
                    own_standing: Standing {
                        membership: memberships[i % 4],
                        roles: vec!["own role".into()],
                    },
                    listed_as_content: i == 6,
                    groups: vec![GroupStanding {
                        group_type: GroupTypeFacts {
                            machine_name: "listed type".into(),
                            private: i == 8,
                            governs: vec!["listed operation".into()],
                            roles: vec![],
                        },
                        standing: Standing {
                            membership: memberships[(i + 1) % 4],
                            roles: vec!["listed role".into()],
                        },
                    }],
                }
            },
            plugins: vec![
                PluginVerdict::Neutral,
                PluginVerdict::Deny,
                PluginVerdict::GrantUnpublished,
                PluginVerdict::Grant,
            ],
        };
        let decision = AccessDecision {
            allowed: i == 7,
            step,
        };
        writeln!(
            input,
            "{}",
            serde_json::json!({"facts": facts, "decision": decision})
        )
        .expect("write fixture");
    }
    drop(input);
    assert!(child.wait().expect("wait for decode test").success());
    println!("direct decode fixtures: {:?}", started.elapsed());
}

// ---------------------------------------------------------------------------
// Viewers that are principals (B400c)
// ---------------------------------------------------------------------------

/// The principal as `trovato_spec --access-principal` reads it (the shape of
/// `permission_lean_differential_test`). Exhaustive, so a new [`Kind`] fails
/// to build here until the model learns it.
fn principal_json(p: &Principal) -> serde_json::Value {
    let (kind, roles): (&str, Vec<String>) = match &p.kind {
        Kind::Anonymous => ("anonymous", Vec::new()),
        Kind::User { roles } => ("user", roles.iter().map(Uuid::to_string).collect()),
        Kind::Admin { roles } => ("admin", roles.iter().map(Uuid::to_string).collect()),
        Kind::System { roles } => ("system", roles.iter().map(Uuid::to_string).collect()),
    };
    let token = p
        .token
        .as_ref()
        .map(|s| s.iter().map(|s| scope_name(*s)).collect::<Vec<_>>());
    serde_json::json!({ "kind": kind, "roles": roles, "token": token })
}

/// A scope's stored name. Exhaustive, like [`principal_json`], so a new
/// [`Scope`] fails to build here until the model learns it.
fn scope_name(s: Scope) -> &'static str {
    match s {
        Scope::ContentRead | Scope::ContentWrite | Scope::Full => s.as_str(),
    }
}

fn principal_role_ids() -> Vec<RoleId> {
    let mut ids = vec![
        well_known::ANONYMOUS_ROLE_ID,
        well_known::AUTHENTICATED_ROLE_ID,
    ];
    ids.extend((10u128..13).map(Uuid::from_u128));
    ids
}

/// The site's role grants, drawn from the permissions the access rule reads.
/// Each role grants `access content` half the time, as `viewer()` biases it.
fn role_grants_map() -> impl Strategy<Value = RoleGrants> {
    let one = (
        prop::collection::btree_set(prop::sample::select(site_permissions()), 0..=4),
        prop::bool::weighted(0.3),
        prop::bool::weighted(0.1),
        prop::bool::weighted(0.1),
    )
        .prop_map(|(mut perms, access, bypass, own)| {
            for (on, p) in [
                (access, "access content"),
                (bypass, "bypass group access"),
                (own, "view own unpublished content"),
            ] {
                if on {
                    perms.insert(p.to_string());
                }
            }
            perms
        });
    prop::collection::vec(one, 5)
        .prop_map(|sets| principal_role_ids().into_iter().zip(sets).collect())
}

fn access_principal() -> impl Strategy<Value = Principal> {
    let roles = prop::sample::subsequence(principal_role_ids(), 0..=3)
        .prop_map(|v| v.into_iter().collect::<BTreeSet<_>>());
    let scopes = prop::sample::subsequence(
        vec![Scope::ContentRead, Scope::ContentWrite, Scope::Full],
        0..=2,
    )
    .prop_map(|v| v.into_iter().collect::<BTreeSet<_>>());
    (
        prop_oneof![3 => Just(0u8), 4 => Just(1u8), 1 => Just(2u8), 1 => Just(3u8)],
        roles,
        prop::option::weighted(0.5, scopes),
    )
        .prop_map(|(k, roles, token)| Principal {
            kind: match k {
                0 => Kind::Anonymous,
                1 => Kind::User { roles },
                2 => Kind::Admin { roles },
                _ => Kind::System { roles },
            },
            token,
        })
}

/// The viewer the principal `p` is under `g`, as the kernel builds it: the
/// account id and site role names from `base`, everything else from the
/// permission model. For a signed in principal this is checked against the
/// request path itself, the role union in a [`UserContext`] narrowed by
/// [`effective_rights`] and read by [`ViewerFacts::of`].
fn viewer_of_principal(p: &Principal, g: &RoleGrants, base: &ViewerFacts) -> ViewerFacts {
    let model = ViewerFacts {
        id: base.id,
        authenticated: !matches!(p.kind, Kind::Anonymous),
        admin: p.bypasses_access(),
        background: p.is_background(),
        permissions: effective_permissions(p, g).into_iter().collect(),
        site_roles: base.site_roles.clone(),
    };
    let union: Vec<String> = p
        .roles()
        .iter()
        .filter_map(|r| g.get(r))
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let ctx = match p.kind {
        Kind::Anonymous => None,
        Kind::User { .. } => Some(UserContext::authenticated(base.id, union)),
        Kind::Admin { .. } => Some(UserContext::administrator(base.id, union)),
        Kind::System { .. } => Some(UserContext::system(base.id, union)),
    };
    if let Some(ctx) = ctx {
        let grant = p
            .token
            .as_ref()
            .map(|s| TokenGrant::new(&s.iter().copied().collect::<Vec<_>>()));
        let of = ViewerFacts::of(&effective_rights(ctx, grant.as_ref()));
        let as_set = |v: &ViewerFacts| v.permissions.iter().cloned().collect::<BTreeSet<_>>();
        assert_eq!(
            (of.authenticated, of.admin, of.background, as_set(&of)),
            (
                model.authenticated,
                model.admin,
                model.background,
                as_set(&model)
            ),
            "the request path and the permission model build different viewers for {p:?}"
        );
    }
    model
}

/// The Rust decision for `principal` under `grants` on `facts`, its viewer
/// built from the permission model.
fn rust_decision_for_principal(
    principal: &Principal,
    grants: &RoleGrants,
    facts: &AccessFacts,
) -> AccessDecision {
    let viewer = viewer_of_principal(principal, grants, &facts.viewer);
    decide_item_access(&AccessFacts {
        viewer,
        ..facts.clone()
    })
}

/// Asks the oracle for the same case and says how the answers differ, if
/// they do.
fn compare_with_lean(
    oracle: &mut Oracle,
    principal: &Principal,
    grants: &RoleGrants,
    facts: &AccessFacts,
    rust: &AccessDecision,
) -> Result<(), String> {
    let line = serde_json::json!({
        "principal": principal_json(principal),
        "role_grants": grants.iter().map(|(r, ps)| serde_json::json!([r, ps])).collect::<Vec<_>>(),
        "facts": facts,
    });
    let lean = oracle.ask_line(&line.to_string());
    let rust_json = serde_json::to_value(rust).expect("decision serializes");
    if lean == rust_json {
        Ok(())
    } else {
        Err(format!(
            "the Rust rule and the Lean model disagree for a principal\n  Rust: {rust_json}\n  Lean: {lean}\n  case: {line}"
        ))
    }
}

/// The row of the per kind counts: anonymous, user, admin, system.
fn kind_index(principal: &Principal) -> usize {
    match principal.kind {
        Kind::Anonymous => 0,
        Kind::User { .. } => 1,
        Kind::Admin { .. } => 2,
        Kind::System { .. } => 3,
    }
}

/// Whether a token holder was allowed by one of its roles' grants.
fn token_allowed_by_role(principal: &Principal, rust: &AccessDecision) -> bool {
    principal.token.is_some() && matches!(rust.step, AccessStep::RoleAny | AccessStep::RoleOwn)
}

/// Every principal kind and deciding step pair that must be compared with the
/// model, and a token holder allowed by a role grant, each found by a search
/// with a fixed seed so the cases are the same on every run, then decided by
/// Rust and Lean alike. The random comparison above reaches each of these only
/// by chance at a small case count; this one reaches each every time.
#[test]
fn every_principal_kind_and_deciding_step_is_compared() {
    let Some(mut oracle) = Oracle::with_args(&["--access-principal"]) else {
        return;
    };
    const WANTED: &[(usize, AccessStep)] = &[
        (0, AccessStep::PublishedFastPath),
        (0, AccessStep::NoGrant),
        (1, AccessStep::PublishedFastPath),
        (1, AccessStep::RoleAny),
        (1, AccessStep::RoleOwn),
        (1, AccessStep::NoGrant),
        (2, AccessStep::Bypass),
        (3, AccessStep::RoleAny),
        (3, AccessStep::NoGrant),
    ];
    // The search reads only the Rust; it finds every case well inside this.
    const DRAWS: usize = 200_000;
    let strategy = (access_principal(), role_grants_map(), facts());
    let mut runner = TestRunner::new_with_rng(
        Config::default(),
        TestRng::from_seed(RngAlgorithm::ChaCha, &[7; 32]),
    );
    let mut found: Vec<Option<(Principal, RoleGrants, AccessFacts)>> = vec![None; WANTED.len()];
    let mut token_case = None;
    for _ in 0..DRAWS {
        if found.iter().all(Option::is_some) && token_case.is_some() {
            break;
        }
        let (principal, grants, facts) = strategy
            .new_tree(&mut runner)
            .expect("the generators always produce a value")
            .current();
        let rust = rust_decision_for_principal(&principal, &grants, &facts);
        let key = (kind_index(&principal), rust.step);
        if let Some(i) = WANTED.iter().position(|w| *w == key)
            && found[i].is_none()
        {
            found[i] = Some((principal.clone(), grants.clone(), facts.clone()));
        }
        if token_case.is_none() && token_allowed_by_role(&principal, &rust) {
            token_case = Some((principal, grants, facts));
        }
    }
    let token_case =
        token_case.expect("the search should find a token holder allowed by a role grant");
    for (case, (kind, step)) in found.into_iter().zip(WANTED) {
        let (principal, grants, facts) = case.unwrap_or_else(|| {
            panic!("the search should find principal kind {kind} decided by {step:?}")
        });
        let rust = rust_decision_for_principal(&principal, &grants, &facts);
        assert_eq!(rust.step, *step);
        if let Err(e) = compare_with_lean(&mut oracle, &principal, &grants, &facts, &rust) {
            panic!("{e}");
        }
    }
    let (principal, grants, facts) = token_case;
    let rust = rust_decision_for_principal(&principal, &grants, &facts);
    assert!(token_allowed_by_role(&principal, &rust));
    if let Err(e) = compare_with_lean(&mut oracle, &principal, &grants, &facts, &rust) {
        panic!("{e}");
    }
}

#[test]
fn the_rust_rule_and_the_lean_model_agree_for_generated_principals() {
    let Some(oracle) = Oracle::with_args(&["--access-principal"]) else {
        return;
    };
    let oracle = RefCell::new(oracle);
    // Per kind (anonymous, user, admin, system), per deciding step.
    let counts = RefCell::new([[0u64; EVERY_STEP.len()]; 4]);
    let tokens_allowed_by_role = RefCell::new(0u64);
    let config = Config {
        failure_persistence: None,
        ..Config::default()
    };
    let cases = config.cases;
    let mut runner = TestRunner::new(config);
    let result = runner.run(
        &(access_principal(), role_grants_map(), facts()),
        |(principal, grants, facts)| {
            let rust = rust_decision_for_principal(&principal, &grants, &facts);
            counts.borrow_mut()[kind_index(&principal)][step_index(rust.step)] += 1;
            if token_allowed_by_role(&principal, &rust) {
                *tokens_allowed_by_role.borrow_mut() += 1;
            }
            compare_with_lean(&mut oracle.borrow_mut(), &principal, &grants, &facts, &rust)
                .map_err(TestCaseError::fail)
        },
    );
    if let Err(e) = result {
        panic!("{e}");
    }
    let counts = counts.into_inner();
    let total: u64 = counts.iter().flatten().sum();
    println!(
        "{total} generated principals ({cases} asked for), each decided alike by Rust and Lean"
    );
    for (name, row) in ["anonymous", "user", "admin", "system"].iter().zip(&counts) {
        println!("  {name}:");
        for &step in EVERY_STEP {
            let n = row[step_index(step)];
            if n > 0 {
                println!("    {:<24} {n:>9}", format!("{step:?}"));
            }
        }
    }
    let tokens = tokens_allowed_by_role.into_inner();
    println!("  a token holder allowed by a role grant: {tokens}");
}
