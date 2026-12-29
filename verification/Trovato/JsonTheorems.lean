import Trovato.Json

/-! Round trips for the serde representation of access facts and decisions. -/

namespace Trovato.JsonTheorems

open Lean (toJson fromJson? FromJson ToJson)
open Trovato.Access Trovato.Json Trovato.Schema

-- The proofs below take a case for each step of the rule and for each shape of an
-- item's facts, more than one theorem's default budget holds.
set_option maxHeartbeats 1000000

theorem canonicalUuid_idem {s c : String} (h : canonicalUuid s = .ok c) :
    canonicalUuid c = .ok c := by
  suffices hc : isCanonicalUuid c = true by simp [canonicalUuid, hc, pure, Except.pure]
  unfold canonicalUuid at h
  split at h
  · cases h
    assumption
  · cases he : uuidCandidate s with
    | error e => simp [he, bind, Except.bind] at h
    | ok candidate =>
      simp only [he, bind, Except.bind] at h
      split at h <;> cases h <;> assumption

theorem StageVisibilityFact_names_nodup : ((ctor_names% StageVisibilityFact).map lower).Nodup := by decide

@[simp] theorem StageVisibilityFact_roundtrip (x : StageVisibilityFact) :
    fromJson? (toJson x) = .ok x := by cases x <;> rfl

theorem RoleScope_names_nodup : ((ctor_names% RoleScope).map lower).Nodup := by decide

@[simp] theorem RoleScope_roundtrip (x : RoleScope) :
    fromJson? (toJson x) = .ok x := by cases x <;> rfl

theorem Membership_names_nodup : ((ctor_names% Trovato.Access.Membership).map snake).Nodup := by decide

@[simp] theorem Membership_roundtrip (x : Trovato.Access.Membership) :
    fromJson? (toJson x) = .ok x := by cases x <;> rfl

theorem PluginVerdict_names_nodup : ((ctor_names% PluginVerdict).map snake).Nodup := by decide

@[simp] theorem PluginVerdict_roundtrip (x : PluginVerdict) :
    fromJson? (toJson x) = .ok x := by cases x <;> rfl

theorem AccessStep_names_nodup : ((ctor_names% AccessStep).map snake).Nodup := by decide

@[simp] theorem AccessStep_roundtrip (x : AccessStep) :
    fromJson? (toJson x) = .ok x := by cases x <;> rfl

private theorem list_roundtrip [ToJson α] [FromJson α]
    (h : ∀ x : α, fromJson? (toJson x) = .ok x) (xs : List α) :
    fromJson? (toJson xs) = .ok xs := by
  change Except.map Array.toList ((xs.toArray.map toJson).mapM fromJson?) = _
  rw [Array.mapM_map]
  have hf : (fromJson? ∘ toJson : α → Except String α) = (fun x => pure (id x)) := funext h
  rw [hf, Array.mapM_pure]
  simp [Except.map, pure, Except.pure]

@[simp] private theorem string_roundtrip (x : String) : fromJson? (toJson x) = .ok x := rfl
@[simp] private theorem strings_roundtrip (xs : List String) : fromJson? (toJson xs) = .ok xs :=
  list_roundtrip string_roundtrip xs

@[simp] private theorem bool_roundtrip (x : Bool) : fromJson? (toJson x) = .ok x := rfl

@[simp] private theorem int_roundtrip (x : Int) : fromJson? (toJson x) = .ok x := by
  cases x <;> rfl

@[simp] private theorem ViewerFacts_roundtrip (f : ViewerFacts)
    (h0 : canonicalUuid f.id = .ok f.id)
    : fromJson? (toJson f) = .ok f := by
  change (do return {
    id := ← canonicalUuid f.id
    authenticated := ← fromJson? (toJson f.authenticated)
    admin := ← fromJson? (toJson f.admin)
    background := ← fromJson? (toJson f.background)
    permissions := ← fromJson? (toJson f.permissions)
    site_roles := ← fromJson? (toJson f.site_roles) } : Except String ViewerFacts) = _
  simp [h0] <;> rfl

@[simp] private theorem OriginalFacts_roundtrip (f : OriginalFacts) :
    fromJson? (toJson f) = .ok f := by
  change (do return {
    content := ← fromJson? (toJson f.content)
    viewable := ← fromJson? (toJson f.viewable)
    editable := ← fromJson? (toJson f.editable)
    deletable := ← fromJson? (toJson f.deletable) } : Except String OriginalFacts) = _
  simp <;> rfl

set_option hygiene false in
/-- One shape of an item's facts: what each of the six fields that are left out
at their default reads as, in the order of `ItemFacts`. -/
local macro "item_case " used:term:max host:term:max menu:term:max target:term:max
    original:term:max tile:term:max : tactic =>
  `(tactic| (
    change (do return {
      id := ← canonicalUuid id
      item_type := ← fromJson? (toJson item_type)
      author_id := ← canonicalUuid author_id
      published := ← fromJson? (toJson published)
      kind := ← fromJson? (toJson kind)
      used_by_viewable := ← $used:term
      host_viewable := ← $host:term
      menu_permission := ← $menu:term
      target_viewable := ← $target:term
      original := ← $original:term
      tile_permission := ← $tile:term } : Except String ItemFacts) = _
    simp_all <;> rfl))

-- Each field that has a default is written only when it differs from it. One
-- theorem for each choice of the media, comment, original, tile and menu facts,
-- so that each stays inside the default heartbeat budget.
private theorem ItemFacts_roundtrip_unused_unhosted_plain_untiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false none target none none))
      = .ok (ItemFacts.mk id item_type author_id published kind false false none target none none) := by
  cases target
  · item_case (pure false) (pure false) (pure none) (pure false)
      (pure none) (pure none)
  · item_case (pure false) (pure false) (pure none) (fromJson? (toJson true))
      (pure none) (pure none)

private theorem ItemFacts_roundtrip_unused_unhosted_plain_untiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false (some menu) target none none))
      = .ok (ItemFacts.mk id item_type author_id published kind false false (some menu) target none none) := by
  cases target
  · item_case (pure false) (pure false) (fromJson? (toJson menu)) (pure false)
      (pure none) (pure none)
  · item_case (pure false) (pure false) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (pure none) (pure none)

private theorem ItemFacts_roundtrip_unused_unhosted_plain_tiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false none target none (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind false false none target none (some tile)) := by
  cases target
  · item_case (pure false) (pure false) (pure none) (pure false)
      (pure none) (fromJson? (toJson tile))
  · item_case (pure false) (pure false) (pure none) (fromJson? (toJson true))
      (pure none) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_unused_unhosted_plain_tiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false (some menu) target none (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind false false (some menu) target none (some tile)) := by
  cases target
  · item_case (pure false) (pure false) (fromJson? (toJson menu)) (pure false)
      (pure none) (fromJson? (toJson tile))
  · item_case (pure false) (pure false) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (pure none) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_unused_unhosted_of_untiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (words : OriginalFacts)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false none target (some words) none))
      = .ok (ItemFacts.mk id item_type author_id published kind false false none target (some words) none) := by
  cases target
  · item_case (pure false) (pure false) (pure none) (pure false)
      (some <$> fromJson? (toJson words)) (pure none)
  · item_case (pure false) (pure false) (pure none) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (pure none)

private theorem ItemFacts_roundtrip_unused_unhosted_of_untiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (words : OriginalFacts)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false (some menu) target (some words) none))
      = .ok (ItemFacts.mk id item_type author_id published kind false false (some menu) target (some words) none) := by
  cases target
  · item_case (pure false) (pure false) (fromJson? (toJson menu)) (pure false)
      (some <$> fromJson? (toJson words)) (pure none)
  · item_case (pure false) (pure false) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (pure none)

private theorem ItemFacts_roundtrip_unused_unhosted_of_tiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (words : OriginalFacts) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false none target (some words) (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind false false none target (some words) (some tile)) := by
  cases target
  · item_case (pure false) (pure false) (pure none) (pure false)
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))
  · item_case (pure false) (pure false) (pure none) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_unused_unhosted_of_tiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (words : OriginalFacts) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false (some menu) target (some words) (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind false false (some menu) target (some words) (some tile)) := by
  cases target
  · item_case (pure false) (pure false) (fromJson? (toJson menu)) (pure false)
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))
  · item_case (pure false) (pure false) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_unused_hosted_plain_untiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true none target none none))
      = .ok (ItemFacts.mk id item_type author_id published kind false true none target none none) := by
  cases target
  · item_case (pure false) (fromJson? (toJson true)) (pure none) (pure false)
      (pure none) (pure none)
  · item_case (pure false) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))
      (pure none) (pure none)

private theorem ItemFacts_roundtrip_unused_hosted_plain_untiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true (some menu) target none none))
      = .ok (ItemFacts.mk id item_type author_id published kind false true (some menu) target none none) := by
  cases target
  · item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson menu)) (pure false)
      (pure none) (pure none)
  · item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (pure none) (pure none)

private theorem ItemFacts_roundtrip_unused_hosted_plain_tiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true none target none (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind false true none target none (some tile)) := by
  cases target
  · item_case (pure false) (fromJson? (toJson true)) (pure none) (pure false)
      (pure none) (fromJson? (toJson tile))
  · item_case (pure false) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))
      (pure none) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_unused_hosted_plain_tiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true (some menu) target none (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind false true (some menu) target none (some tile)) := by
  cases target
  · item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson menu)) (pure false)
      (pure none) (fromJson? (toJson tile))
  · item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (pure none) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_unused_hosted_of_untiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (words : OriginalFacts)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true none target (some words) none))
      = .ok (ItemFacts.mk id item_type author_id published kind false true none target (some words) none) := by
  cases target
  · item_case (pure false) (fromJson? (toJson true)) (pure none) (pure false)
      (some <$> fromJson? (toJson words)) (pure none)
  · item_case (pure false) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (pure none)

private theorem ItemFacts_roundtrip_unused_hosted_of_untiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (words : OriginalFacts)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true (some menu) target (some words) none))
      = .ok (ItemFacts.mk id item_type author_id published kind false true (some menu) target (some words) none) := by
  cases target
  · item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson menu)) (pure false)
      (some <$> fromJson? (toJson words)) (pure none)
  · item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (pure none)

private theorem ItemFacts_roundtrip_unused_hosted_of_tiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (words : OriginalFacts) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true none target (some words) (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind false true none target (some words) (some tile)) := by
  cases target
  · item_case (pure false) (fromJson? (toJson true)) (pure none) (pure false)
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))
  · item_case (pure false) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_unused_hosted_of_tiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (words : OriginalFacts) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true (some menu) target (some words) (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind false true (some menu) target (some words) (some tile)) := by
  cases target
  · item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson menu)) (pure false)
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))
  · item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_used_unhosted_plain_untiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false none target none none))
      = .ok (ItemFacts.mk id item_type author_id published kind true false none target none none) := by
  cases target
  · item_case (fromJson? (toJson true)) (pure false) (pure none) (pure false)
      (pure none) (pure none)
  · item_case (fromJson? (toJson true)) (pure false) (pure none) (fromJson? (toJson true))
      (pure none) (pure none)

private theorem ItemFacts_roundtrip_used_unhosted_plain_untiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false (some menu) target none none))
      = .ok (ItemFacts.mk id item_type author_id published kind true false (some menu) target none none) := by
  cases target
  · item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson menu)) (pure false)
      (pure none) (pure none)
  · item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (pure none) (pure none)

private theorem ItemFacts_roundtrip_used_unhosted_plain_tiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false none target none (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind true false none target none (some tile)) := by
  cases target
  · item_case (fromJson? (toJson true)) (pure false) (pure none) (pure false)
      (pure none) (fromJson? (toJson tile))
  · item_case (fromJson? (toJson true)) (pure false) (pure none) (fromJson? (toJson true))
      (pure none) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_used_unhosted_plain_tiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false (some menu) target none (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind true false (some menu) target none (some tile)) := by
  cases target
  · item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson menu)) (pure false)
      (pure none) (fromJson? (toJson tile))
  · item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (pure none) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_used_unhosted_of_untiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (words : OriginalFacts)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false none target (some words) none))
      = .ok (ItemFacts.mk id item_type author_id published kind true false none target (some words) none) := by
  cases target
  · item_case (fromJson? (toJson true)) (pure false) (pure none) (pure false)
      (some <$> fromJson? (toJson words)) (pure none)
  · item_case (fromJson? (toJson true)) (pure false) (pure none) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (pure none)

private theorem ItemFacts_roundtrip_used_unhosted_of_untiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (words : OriginalFacts)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false (some menu) target (some words) none))
      = .ok (ItemFacts.mk id item_type author_id published kind true false (some menu) target (some words) none) := by
  cases target
  · item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson menu)) (pure false)
      (some <$> fromJson? (toJson words)) (pure none)
  · item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (pure none)

private theorem ItemFacts_roundtrip_used_unhosted_of_tiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (words : OriginalFacts) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false none target (some words) (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind true false none target (some words) (some tile)) := by
  cases target
  · item_case (fromJson? (toJson true)) (pure false) (pure none) (pure false)
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))
  · item_case (fromJson? (toJson true)) (pure false) (pure none) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_used_unhosted_of_tiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (words : OriginalFacts) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false (some menu) target (some words) (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind true false (some menu) target (some words) (some tile)) := by
  cases target
  · item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson menu)) (pure false)
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))
  · item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_used_hosted_plain_untiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true none target none none))
      = .ok (ItemFacts.mk id item_type author_id published kind true true none target none none) := by
  cases target
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (pure false)
      (pure none) (pure none)
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))
      (pure none) (pure none)

private theorem ItemFacts_roundtrip_used_hosted_plain_untiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true (some menu) target none none))
      = .ok (ItemFacts.mk id item_type author_id published kind true true (some menu) target none none) := by
  cases target
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson menu)) (pure false)
      (pure none) (pure none)
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (pure none) (pure none)

private theorem ItemFacts_roundtrip_used_hosted_plain_tiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true none target none (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind true true none target none (some tile)) := by
  cases target
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (pure false)
      (pure none) (fromJson? (toJson tile))
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))
      (pure none) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_used_hosted_plain_tiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true (some menu) target none (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind true true (some menu) target none (some tile)) := by
  cases target
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson menu)) (pure false)
      (pure none) (fromJson? (toJson tile))
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (pure none) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_used_hosted_of_untiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (words : OriginalFacts)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true none target (some words) none))
      = .ok (ItemFacts.mk id item_type author_id published kind true true none target (some words) none) := by
  cases target
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (pure false)
      (some <$> fromJson? (toJson words)) (pure none)
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (pure none)

private theorem ItemFacts_roundtrip_used_hosted_of_untiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (words : OriginalFacts)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true (some menu) target (some words) none))
      = .ok (ItemFacts.mk id item_type author_id published kind true true (some menu) target (some words) none) := by
  cases target
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson menu)) (pure false)
      (some <$> fromJson? (toJson words)) (pure none)
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (pure none)

private theorem ItemFacts_roundtrip_used_hosted_of_tiled_unlinked (id item_type author_id : String)
    (published : Bool) (kind : Int) (target : Bool) (words : OriginalFacts) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true none target (some words) (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind true true none target (some words) (some tile)) := by
  cases target
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (pure false)
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))

private theorem ItemFacts_roundtrip_used_hosted_of_tiled_linked (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : String) (target : Bool) (words : OriginalFacts) (tile : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true (some menu) target (some words) (some tile)))
      = .ok (ItemFacts.mk id item_type author_id published kind true true (some menu) target (some words) (some tile)) := by
  cases target
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson menu)) (pure false)
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))
  · item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson menu)) (fromJson? (toJson true))
      (some <$> fromJson? (toJson words)) (fromJson? (toJson tile))

@[simp] private theorem ItemFacts_roundtrip (f : ItemFacts)
    (h0 : canonicalUuid f.id = .ok f.id)
    (h1 : canonicalUuid f.author_id = .ok f.author_id)
    : fromJson? (toJson f) = .ok f := by
  cases f with
  | mk id item_type author_id published kind used host menu target original tile =>
  cases used <;> cases host <;> rcases original with _ | words <;> rcases tile with _ | tile <;>
    rcases menu with _ | menu
  · exact ItemFacts_roundtrip_unused_unhosted_plain_untiled_unlinked _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_unhosted_plain_untiled_linked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_unhosted_plain_tiled_unlinked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_unhosted_plain_tiled_linked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_unhosted_of_untiled_unlinked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_unhosted_of_untiled_linked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_unhosted_of_tiled_unlinked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_unhosted_of_tiled_linked _ _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_hosted_plain_untiled_unlinked _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_hosted_plain_untiled_linked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_hosted_plain_tiled_unlinked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_hosted_plain_tiled_linked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_hosted_of_untiled_unlinked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_hosted_of_untiled_linked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_hosted_of_tiled_unlinked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_unused_hosted_of_tiled_linked _ _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_unhosted_plain_untiled_unlinked _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_unhosted_plain_untiled_linked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_unhosted_plain_tiled_unlinked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_unhosted_plain_tiled_linked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_unhosted_of_untiled_unlinked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_unhosted_of_untiled_linked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_unhosted_of_tiled_unlinked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_unhosted_of_tiled_linked _ _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_hosted_plain_untiled_unlinked _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_hosted_plain_untiled_linked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_hosted_plain_tiled_unlinked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_hosted_plain_tiled_linked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_hosted_of_untiled_unlinked _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_hosted_of_untiled_linked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_hosted_of_tiled_unlinked _ _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_used_hosted_of_tiled_linked _ _ _ _ _ _ _ _ _ h0 h1

@[simp] private theorem stage_roundtrip (s : StageFacts) : fromJson? (toJson s) = .ok s := by
  cases s with
  | Missing => rfl
  | Found name visibility => cases visibility <;> rfl

@[simp] private theorem GroupRoleFacts_roundtrip (f : GroupRoleFacts)
    : fromJson? (toJson f) = .ok f := by
  change (do return {
    name := ← fromJson? (toJson f.name)
    scope := ← fromJson? (toJson f.scope)
    site_roles := ← fromJson? (toJson f.site_roles)
    admin := ← fromJson? (toJson f.admin)
    permissions := ← fromJson? (toJson f.permissions) } : Except String GroupRoleFacts) = _
  simp <;> rfl

@[simp] private theorem GroupTypeFacts_roundtrip (f : GroupTypeFacts)
    : fromJson? (toJson f) = .ok f := by
  change (do return {
    machine_name := ← fromJson? (toJson f.machine_name)
    «private» := ← fromJson? (toJson f.«private»)
    governs := ← fromJson? (toJson f.governs)
    roles := ← fromJson? (toJson f.roles) } : Except String GroupTypeFacts) = _
  simp [list_roundtrip] <;> rfl

@[simp] private theorem Standing_roundtrip (f : Standing)
    : fromJson? (toJson f) = .ok f := by
  change (do return {
    membership := ← fromJson? (toJson f.membership)
    roles := ← fromJson? (toJson f.roles) } : Except String Standing) = _
  simp <;> rfl

@[simp] private theorem GroupStanding_roundtrip (f : GroupStanding)
    : fromJson? (toJson f) = .ok f := by
  change (do return {
    group_type := ← fromJson? (toJson f.group_type)
    standing := ← fromJson? (toJson f.standing) } : Except String GroupStanding) = _
  simp <;> rfl

@[simp] private theorem groups_roundtrip (f : GroupAccessFacts) : fromJson? (toJson f) = .ok f := by
  cases f with
  | Unreadable => rfl
  | Read own standing listed groups =>
    cases own with
    | none =>
      change (do return GroupAccessFacts.Read none (← fromJson? (toJson standing)) listed (← fromJson? (toJson groups)) : Except String GroupAccessFacts) = _
      simp [list_roundtrip] <;> rfl
    | some g =>
      change (do return GroupAccessFacts.Read (← some <$> fromJson? (toJson g)) (← fromJson? (toJson standing)) listed (← fromJson? (toJson groups)) : Except String GroupAccessFacts) = _
      simp [list_roundtrip] <;> rfl

theorem facts_roundtrip (f : AccessFacts)
    (h0 : canonicalUuid f.viewer.id = .ok f.viewer.id)
    (h1 : canonicalUuid f.item.id = .ok f.item.id)
    (h2 : canonicalUuid f.item.author_id = .ok f.item.author_id)
    : fromJson? (toJson f) = .ok f := by
  change (do return {
    operation := ← fromJson? (toJson f.operation)
    viewer := ← fromJson? (toJson f.viewer)
    item := ← fromJson? (toJson f.item)
    stage := ← fromJson? (toJson f.stage)
    groups := ← fromJson? (toJson f.groups)
    plugins := ← fromJson? (toJson f.plugins) } : Except String AccessFacts) = _
  simp [list_roundtrip, h0, h1, h2] <;> rfl

theorem decision_roundtrip (d : AccessDecision) : fromJson? (toJson d) = .ok d := by
  cases d with
  | mk allowed step => cases step <;> rfl

end Trovato.JsonTheorems
