import Trovato.Json

/-! Round trips for the serde representation of access facts and decisions. -/

namespace Trovato.JsonTheorems

open Lean (toJson fromJson? FromJson ToJson)
open Trovato.Access Trovato.Json Trovato.Schema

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

-- The kernel checks each step's name, so the proof does not grow with the
-- elaborator's cost of reducing every name of the type for every case.
private theorem AccessStep_roundtrip_option (x : AccessStep) :
    (fromJson? (toJson x) : Except String AccessStep).toOption = some x := by
  cases x <;> decide +kernel

@[simp] theorem AccessStep_roundtrip (x : AccessStep) :
    fromJson? (toJson x) = .ok x := by
  have h := AccessStep_roundtrip_option x
  revert h
  cases (fromJson? (toJson x) : Except String AccessStep) <;> simp [Except.toOption]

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

set_option hygiene false in
/-- One shape of an item's facts: what each of the six fields that are left out
at their default reads as, in the order of `ItemFacts`. -/
local macro "item_case " used:term:max host:term:max owned:term:max perm:term:max
    menu:term:max target:term:max : tactic =>
  `(tactic| (
    change (do return {
      id := ← canonicalUuid id
      item_type := ← fromJson? (toJson item_type)
      author_id := ← canonicalUuid author_id
      published := ← fromJson? (toJson published)
      kind := ← fromJson? (toJson kind)
      used_by_viewable := ← $used:term
      host_viewable := ← $host:term
      tag_owned := ← $owned:term
      owner_permission := ← $perm:term
      menu_permission := ← $menu:term
      target_viewable := ← $target:term } : Except String ItemFacts) = _
    simp_all <;> rfl))

-- Each field that has a default is written only when it differs from it. One
-- theorem for each choice of the six, each in a declaration of its own, so
-- that none grows with the number of facts; then one for each choice of the
-- media, the comment and the two tag facts, over the two menu link facts.

private theorem ItemFacts_roundtrip_false_false_false_false_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false false none false))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false false none false) := by
  item_case (pure false) (pure false) (pure false) (pure false) (pure none) (pure false)

private theorem ItemFacts_roundtrip_false_false_false_false_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false false none true))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false false none true) := by
  item_case (pure false) (pure false) (pure false) (pure false) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_false_false_false_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false false (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false false (some perm) false) := by
  item_case (pure false) (pure false) (pure false) (pure false) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_false_false_false_false_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false false (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false false (some perm) true) := by
  item_case (pure false) (pure false) (pure false) (pure false) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_false_false_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false false menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false false menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_false_false_false_false_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_false_false_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_false_false_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_false_false_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_false_false_false_true_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false true none false))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false true none false) := by
  item_case (pure false) (pure false) (pure false) (fromJson? (toJson true)) (pure none) (pure false)

private theorem ItemFacts_roundtrip_false_false_false_true_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false true none true))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false true none true) := by
  item_case (pure false) (pure false) (pure false) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_false_false_true_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false true (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false true (some perm) false) := by
  item_case (pure false) (pure false) (pure false) (fromJson? (toJson true)) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_false_false_false_true_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false true (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false true (some perm) true) := by
  item_case (pure false) (pure false) (pure false) (fromJson? (toJson true)) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_false_false_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false false true menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind false false false true menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_false_false_false_true_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_false_true_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_false_true_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_false_true_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_false_false_true_false_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true false none false))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true false none false) := by
  item_case (pure false) (pure false) (fromJson? (toJson true)) (pure false) (pure none) (pure false)

private theorem ItemFacts_roundtrip_false_false_true_false_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true false none true))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true false none true) := by
  item_case (pure false) (pure false) (fromJson? (toJson true)) (pure false) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_false_true_false_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true false (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true false (some perm) false) := by
  item_case (pure false) (pure false) (fromJson? (toJson true)) (pure false) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_false_false_true_false_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true false (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true false (some perm) true) := by
  item_case (pure false) (pure false) (fromJson? (toJson true)) (pure false) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_false_true_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true false menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true false menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_false_false_true_false_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_true_false_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_true_false_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_true_false_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_false_false_true_true_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true true none false))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true true none false) := by
  item_case (pure false) (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (pure false)

private theorem ItemFacts_roundtrip_false_false_true_true_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true true none true))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true true none true) := by
  item_case (pure false) (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_false_true_true_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true true (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true true (some perm) false) := by
  item_case (pure false) (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_false_false_true_true_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true true (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true true (some perm) true) := by
  item_case (pure false) (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_false_true_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false false true true menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind false false true true menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_false_false_true_true_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_true_true_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_true_true_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_true_true_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_false_true_false_false_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false false none false))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false false none false) := by
  item_case (pure false) (fromJson? (toJson true)) (pure false) (pure false) (pure none) (pure false)

private theorem ItemFacts_roundtrip_false_true_false_false_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false false none true))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false false none true) := by
  item_case (pure false) (fromJson? (toJson true)) (pure false) (pure false) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_true_false_false_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false false (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false false (some perm) false) := by
  item_case (pure false) (fromJson? (toJson true)) (pure false) (pure false) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_false_true_false_false_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false false (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false false (some perm) true) := by
  item_case (pure false) (fromJson? (toJson true)) (pure false) (pure false) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_true_false_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false false menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false false menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_false_true_false_false_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_false_false_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_false_false_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_false_false_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_false_true_false_true_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false true none false))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false true none false) := by
  item_case (pure false) (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (pure none) (pure false)

private theorem ItemFacts_roundtrip_false_true_false_true_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false true none true))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false true none true) := by
  item_case (pure false) (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_true_false_true_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false true (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false true (some perm) false) := by
  item_case (pure false) (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_false_true_false_true_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false true (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false true (some perm) true) := by
  item_case (pure false) (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_true_false_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true false true menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind false true false true menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_false_true_false_true_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_false_true_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_false_true_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_false_true_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_false_true_true_false_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true false none false))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true false none false) := by
  item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (pure none) (pure false)

private theorem ItemFacts_roundtrip_false_true_true_false_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true false none true))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true false none true) := by
  item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_true_true_false_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true false (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true false (some perm) false) := by
  item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_false_true_true_false_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true false (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true false (some perm) true) := by
  item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_true_true_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true false menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true false menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_false_true_true_false_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_true_false_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_true_false_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_true_false_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_false_true_true_true_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true true none false))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true true none false) := by
  item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (pure false)

private theorem ItemFacts_roundtrip_false_true_true_true_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true true none true))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true true none true) := by
  item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_true_true_true_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true true (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true true (some perm) false) := by
  item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_false_true_true_true_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true true (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true true (some perm) true) := by
  item_case (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_false_true_true_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind false true true true menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind false true true true menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_false_true_true_true_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_true_true_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_true_true_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_true_true_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_true_false_false_false_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false false none false))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false false none false) := by
  item_case (fromJson? (toJson true)) (pure false) (pure false) (pure false) (pure none) (pure false)

private theorem ItemFacts_roundtrip_true_false_false_false_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false false none true))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false false none true) := by
  item_case (fromJson? (toJson true)) (pure false) (pure false) (pure false) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_false_false_false_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false false (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false false (some perm) false) := by
  item_case (fromJson? (toJson true)) (pure false) (pure false) (pure false) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_true_false_false_false_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false false (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false false (some perm) true) := by
  item_case (fromJson? (toJson true)) (pure false) (pure false) (pure false) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_false_false_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false false menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false false menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_true_false_false_false_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_false_false_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_false_false_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_false_false_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_true_false_false_true_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false true none false))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false true none false) := by
  item_case (fromJson? (toJson true)) (pure false) (pure false) (fromJson? (toJson true)) (pure none) (pure false)

private theorem ItemFacts_roundtrip_true_false_false_true_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false true none true))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false true none true) := by
  item_case (fromJson? (toJson true)) (pure false) (pure false) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_false_false_true_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false true (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false true (some perm) false) := by
  item_case (fromJson? (toJson true)) (pure false) (pure false) (fromJson? (toJson true)) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_true_false_false_true_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false true (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false true (some perm) true) := by
  item_case (fromJson? (toJson true)) (pure false) (pure false) (fromJson? (toJson true)) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_false_false_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false false true menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind true false false true menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_true_false_false_true_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_false_true_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_false_true_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_false_true_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_true_false_true_false_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true false none false))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true false none false) := by
  item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (pure false) (pure none) (pure false)

private theorem ItemFacts_roundtrip_true_false_true_false_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true false none true))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true false none true) := by
  item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (pure false) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_false_true_false_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true false (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true false (some perm) false) := by
  item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (pure false) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_true_false_true_false_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true false (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true false (some perm) true) := by
  item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (pure false) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_false_true_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true false menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true false menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_true_false_true_false_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_true_false_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_true_false_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_true_false_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_true_false_true_true_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true true none false))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true true none false) := by
  item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (pure false)

private theorem ItemFacts_roundtrip_true_false_true_true_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true true none true))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true true none true) := by
  item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_false_true_true_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true true (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true true (some perm) false) := by
  item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_true_false_true_true_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true true (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true true (some perm) true) := by
  item_case (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_false_true_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true false true true menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind true false true true menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_true_false_true_true_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_true_true_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_true_true_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_true_true_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_true_true_false_false_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false false none false))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false false none false) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (pure false) (pure none) (pure false)

private theorem ItemFacts_roundtrip_true_true_false_false_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false false none true))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false false none true) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (pure false) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_true_false_false_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false false (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false false (some perm) false) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (pure false) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_true_true_false_false_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false false (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false false (some perm) true) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (pure false) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_true_false_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false false menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false false menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_true_true_false_false_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_false_false_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_false_false_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_false_false_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_true_true_false_true_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false true none false))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false true none false) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (pure none) (pure false)

private theorem ItemFacts_roundtrip_true_true_false_true_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false true none true))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false true none true) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_true_false_true_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false true (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false true (some perm) false) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_true_true_false_true_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false true (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false true (some perm) true) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (fromJson? (toJson true)) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_true_false_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true false true menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind true true false true menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_true_true_false_true_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_false_true_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_false_true_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_false_true_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_true_true_true_false_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true false none false))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true false none false) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (pure none) (pure false)

private theorem ItemFacts_roundtrip_true_true_true_false_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true false none true))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true false none true) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_true_true_false_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true false (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true false (some perm) false) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_true_true_true_false_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true false (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true false (some perm) true) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure false) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_true_true_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true false menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true false menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_true_true_true_false_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_true_false_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_true_false_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_true_false_some_true _ _ _ _ _ _ h0 h1

private theorem ItemFacts_roundtrip_true_true_true_true_none_false (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true true none false))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true true none false) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (pure false)

private theorem ItemFacts_roundtrip_true_true_true_true_none_true (id item_type author_id : String)
    (published : Bool) (kind : Int)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true true none true))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true true none true) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (pure none) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_true_true_true_some_false (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true true (some perm) false))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true true (some perm) false) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson perm)) (pure false)

private theorem ItemFacts_roundtrip_true_true_true_true_some_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (perm : String)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true true (some perm) true))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true true (some perm) true) := by
  item_case (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson true)) (fromJson? (toJson perm)) (fromJson? (toJson true))

private theorem ItemFacts_roundtrip_true_true_true_true (id item_type author_id : String)
    (published : Bool) (kind : Int) (menu : Option String) (target : Bool)
    (h0 : canonicalUuid id = .ok id) (h1 : canonicalUuid author_id = .ok author_id) :
    fromJson? (toJson (ItemFacts.mk id item_type author_id published kind true true true true menu target))
      = .ok (ItemFacts.mk id item_type author_id published kind true true true true menu target) := by
  rcases menu with _ | perm <;> cases target
  · exact ItemFacts_roundtrip_true_true_true_true_none_false _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_true_true_none_true _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_true_true_some_false _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_true_true_some_true _ _ _ _ _ _ h0 h1

@[simp] private theorem ItemFacts_roundtrip (f : ItemFacts)
    (h0 : canonicalUuid f.id = .ok f.id)
    (h1 : canonicalUuid f.author_id = .ok f.author_id)
    : fromJson? (toJson f) = .ok f := by
  -- `used_by_viewable`, `host_viewable`, `tag_owned`, `owner_permission`,
  -- `menu_permission` and `target_viewable` are each written only when they
  -- differ from their default, and read as it when absent.
  cases f with
  | mk id item_type author_id published kind used host owned perm menu target =>
  cases used <;> cases host <;> cases owned <;> cases perm
  · exact ItemFacts_roundtrip_false_false_false_false _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_false_true _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_true_false _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_false_true_true _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_false_false _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_false_true _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_true_false _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_false_true_true_true _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_false_false _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_false_true _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_true_false _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_false_true_true _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_false_false _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_false_true _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_true_false _ _ _ _ _ _ _ h0 h1
  · exact ItemFacts_roundtrip_true_true_true_true _ _ _ _ _ _ _ h0 h1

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

-- Checked by the kernel case by case, as [`AccessStep_roundtrip`] is.
private theorem decision_roundtrip_allowed (step : AccessStep) :
    (fromJson? (toJson (AccessDecision.mk true step)) : Except String AccessDecision).toOption
      = some (AccessDecision.mk true step) := by
  cases step <;> decide +kernel

private theorem decision_roundtrip_denied (step : AccessStep) :
    (fromJson? (toJson (AccessDecision.mk false step)) : Except String AccessDecision).toOption
      = some (AccessDecision.mk false step) := by
  cases step <;> decide +kernel

private theorem decision_roundtrip_option (d : AccessDecision) :
    (fromJson? (toJson d) : Except String AccessDecision).toOption = some d := by
  cases d with
  | mk allowed step =>
    cases allowed
    · exact decision_roundtrip_denied step
    · exact decision_roundtrip_allowed step

theorem decision_roundtrip (d : AccessDecision) : fromJson? (toJson d) = .ok d := by
  have h := decision_roundtrip_option d
  revert h
  cases (fromJson? (toJson d) : Except String AccessDecision) <;> simp [Except.toOption]

end Trovato.JsonTheorems
