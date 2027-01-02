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

@[simp] private theorem OriginalFacts_roundtrip (f : OriginalFacts) :
    fromJson? (toJson f) = .ok f := by
  change (do return {
    content := ← fromJson? (toJson f.content)
    viewable := ← fromJson? (toJson f.viewable)
    editable := ← fromJson? (toJson f.editable)
    deletable := ← fromJson? (toJson f.deletable) } : Except String OriginalFacts) = _
  simp <;> rfl

-- An object's fields read through `List.lookup` on the pairs it was made of,
-- when no two of them have one key.
private theorem raw_get_ofList (L : List (String × Lean.Json))
    (hd : L.Pairwise (fun a b => ¬ compare a.1 b.1 = .eq)) (k : String) :
    (Std.TreeMap.Raw.ofList L compare).get? k = L.lookup k := by
  rw [Std.TreeMap.Raw.get?_eq_getElem?]
  cases h : L.lookup k with
  | none =>
    apply Std.TreeMap.Raw.getElem?_ofList_of_contains_eq_false
    rw [List.lookup_eq_none_iff] at h
    simp only [List.contains_eq_any_beq, List.any_eq_false, List.mem_map]
    rintro _ ⟨p, hp, rfl⟩
    have := h p hp
    simp_all [bne]
  | some v =>
    apply Std.TreeMap.Raw.getElem?_ofList_of_mem (k := k) (Std.ReflCmp.compare_self) hd
    obtain ⟨l1, l2, rfl, -⟩ := List.lookup_eq_some_iff.mp h
    simp

private theorem lookup_append (l1 l2 : List (String × Lean.Json)) (k : String) :
    (l1 ++ l2).lookup k = (l1.lookup k).or (l2.lookup k) := by
  induction l1 with
  | nil => simp
  | cons p t ih =>
    obtain ⟨a, b⟩ := p
    simp only [List.cons_append, List.lookup_cons]
    split <;> simp_all

private theorem getObjVal_mkObj (L : List (String × Lean.Json))
    (hd : L.Pairwise (fun a b => ¬ compare a.1 b.1 = .eq)) (k : String) :
    (Lean.Json.mkObj L).getObjVal? k = (L.lookup k).elim (.error s!"property not found: {k}") .ok := by
  simp only [Lean.Json.mkObj, Lean.Json.getObjVal?, raw_get_ofList L hd]
  cases L.lookup k <;> rfl

private theorem getOptD_mkObj [FromJson α] (L : List (String × Lean.Json))
    (hd : L.Pairwise (fun a b => ¬ compare a.1 b.1 = .eq)) (k : String) (d : α) :
    getOptD (Lean.Json.mkObj L) k d = (L.lookup k).elim (pure d) fromJson? := by
  unfold getOptD
  rw [getObjVal_mkObj L hd]
  cases L.lookup k <;> rfl

private theorem lookup_ite (c : Prop) [Decidable c] (l : List (String × Lean.Json)) (k : String) :
    (if c then l else []).lookup k = if c then l.lookup k else none := by
  split <;> rfl

private def itemPairs (f : ItemFacts) : List (String × Lean.Json) := [
    ("id", toJson f.id),
    ("item_type", toJson f.item_type),
    ("author_id", toJson f.author_id),
    ("published", toJson f.published),
    ("kind", toJson f.kind)]
    ++ (if f.used_by_viewable then [("used_by_viewable", toJson true)] else [])
    ++ (if f.host_viewable then [("host_viewable", toJson true)] else [])
    ++ (if f.tag_owned then [("tag_owned", toJson true)] else [])
    ++ (if f.owner_permission then [("owner_permission", toJson true)] else [])
    ++ (match f.menu_permission with
      | some p => [("menu_permission", toJson p)]
      | none => [])
    ++ (if f.target_viewable then [("target_viewable", toJson true)] else [])
    ++ (match f.original with
      | some o => [("original", toJson o)]
      | none => [])
    ++ (match f.tile_permission with
      | some p => [("tile_permission", toJson p)]
      | none => [])
    ++ (if f.account_active then [("account_active", toJson true)] else [])

private theorem toJson_item (f : ItemFacts) : toJson f = Lean.Json.mkObj (itemPairs f) := rfl

private def itemKeys : List String := ["id", "item_type", "author_id", "published", "kind",
  "used_by_viewable", "host_viewable", "tag_owned", "owner_permission", "menu_permission",
  "target_viewable", "original", "tile_permission", "account_active"]

private theorem itemKeys_distinct : itemKeys.Pairwise (fun a b => ¬ compare a b = .eq) := by
  decide

private theorem getObjValD_mkObj (L : List (String × Lean.Json))
    (hd : L.Pairwise (fun a b => ¬ compare a.1 b.1 = .eq)) (k : String) :
    (Lean.Json.mkObj L).getObjValD k = (L.lookup k).getD .null := by
  unfold Lean.Json.getObjValD
  rw [getObjVal_mkObj L hd]
  cases L.lookup k <;> rfl

private theorem ite_keys (c : Prop) [Decidable c] (k : String) (v : Lean.Json) :
    List.Sublist ((if c then [(k, v)] else []).map Prod.fst) [k] := by
  split <;> simp

private theorem menu_keys (m : Option String) :
    List.Sublist ((match m with
      | some p => [("menu_permission", toJson p)]
      | none => []).map Prod.fst) ["menu_permission"] := by
  cases m <;> simp

private theorem original_keys (o : Option OriginalFacts) :
    List.Sublist ((match o with
      | some w => [("original", toJson w)]
      | none => []).map Prod.fst) ["original"] := by
  cases o <;> simp

private theorem tile_keys (m : Option String) :
    List.Sublist ((match m with
      | some p => [("tile_permission", toJson p)]
      | none => []).map Prod.fst) ["tile_permission"] := by
  cases m <;> simp

private theorem itemPairs_keys (f : ItemFacts) :
    List.Sublist ((itemPairs f).map Prod.fst) itemKeys := by
  unfold itemPairs itemKeys
  simp only [List.map_append]
  have h := (((((((((List.Sublist.refl ((["id", "item_type", "author_id", "published", "kind"] :
      List String))).append
    (ite_keys (f.used_by_viewable = true) "used_by_viewable" (toJson true))).append (ite_keys (f.host_viewable = true) "host_viewable" (toJson true))).append
    (ite_keys (f.tag_owned = true) "tag_owned" (toJson true))).append (ite_keys (f.owner_permission = true) "owner_permission" (toJson true))).append
    (menu_keys f.menu_permission)).append (ite_keys (f.target_viewable = true) "target_viewable" (toJson true))).append
    (original_keys f.original)).append (tile_keys f.tile_permission)).append
    (ite_keys (f.account_active = true) "account_active" (toJson true))
  simpa using h

private theorem itemPairs_distinct (f : ItemFacts) :
    (itemPairs f).Pairwise (fun a b => ¬ compare a.1 b.1 = .eq) := by
  have h := itemKeys_distinct.sublist (itemPairs_keys f)
  rwa [List.pairwise_map] at h

private theorem lookup_menu (m : Option String) (k : String) :
    (match m with
      | some p => [("menu_permission", toJson p)]
      | none => []).lookup k = if k = "menu_permission" then m.map toJson else none := by
  cases m with
  | none => simp
  | some p =>
    by_cases h : k = "menu_permission"
    · simp [h]
    · have hb : (k == "menu_permission") = false := by simpa using h
      simp [List.lookup_cons, hb, h]

private theorem lookup_original (o : Option OriginalFacts) (k : String) :
    (match o with
      | some w => [("original", toJson w)]
      | none => []).lookup k = if k = "original" then o.map toJson else none := by
  cases o with
  | none => simp
  | some w =>
    by_cases h : k = "original"
    · simp [h]
    · have hb : (k == "original") = false := by simpa using h
      simp [List.lookup_cons, hb, h]

private theorem lookup_tile (m : Option String) (k : String) :
    (match m with
      | some p => [("tile_permission", toJson p)]
      | none => []).lookup k = if k = "tile_permission" then m.map toJson else none := by
  cases m with
  | none => simp
  | some p =>
    by_cases h : k = "tile_permission"
    · simp [h]
    · have hb : (k == "tile_permission") = false := by simpa using h
      simp [List.lookup_cons, hb, h]

-- The lookup of `k` in an item's pairs.
local macro "item_lookup" : tactic => `(tactic| (
  unfold itemPairs
  simp only [lookup_append, lookup_ite, lookup_menu, lookup_original, lookup_tile, List.lookup_cons, List.lookup_nil]
  simp))

private theorem ok_bind {ε α β : Type} (a : α) (g : α → Except ε β) : (Except.ok a >>= g) = g a := rfl

@[simp] private theorem ItemFacts_roundtrip (f : ItemFacts)
    (h0 : canonicalUuid f.id = .ok f.id)
    (h1 : canonicalUuid f.author_id = .ok f.author_id)
    : fromJson? (toJson f) = .ok f := by
  have hd := itemPairs_distinct f
  have l_id : (itemPairs f).lookup "id" = some (toJson f.id) := by item_lookup
  have l_type : (itemPairs f).lookup "item_type" = some (toJson f.item_type) := by item_lookup
  have l_author : (itemPairs f).lookup "author_id" = some (toJson f.author_id) := by item_lookup
  have l_pub : (itemPairs f).lookup "published" = some (toJson f.published) := by item_lookup
  have l_kind : (itemPairs f).lookup "kind" = some (toJson f.kind) := by item_lookup
  have l_used : (itemPairs f).lookup "used_by_viewable"
      = if f.used_by_viewable then some (toJson true) else none := by item_lookup
  have l_host : (itemPairs f).lookup "host_viewable"
      = if f.host_viewable then some (toJson true) else none := by item_lookup
  have l_owned : (itemPairs f).lookup "tag_owned"
      = if f.tag_owned then some (toJson true) else none := by item_lookup
  have l_perm : (itemPairs f).lookup "owner_permission"
      = if f.owner_permission then some (toJson true) else none := by item_lookup
  have l_menu : (itemPairs f).lookup "menu_permission" = f.menu_permission.map toJson := by
    item_lookup
  have l_target : (itemPairs f).lookup "target_viewable"
      = if f.target_viewable then some (toJson true) else none := by item_lookup
  have l_original : (itemPairs f).lookup "original" = f.original.map toJson := by
    item_lookup
  have l_tile : (itemPairs f).lookup "tile_permission" = f.tile_permission.map toJson := by
    item_lookup
  have l_active : (itemPairs f).lookup "account_active"
      = if f.account_active then some (toJson true) else none := by item_lookup
  have flag : ∀ (c : Bool), (Option.elim (if c then some (toJson true) else none)
      (pure false) fromJson? : Except String Bool) = .ok c := by
    intro c; cases c <;> rfl
  have menu : (Option.elim (f.menu_permission.map toJson) (pure none) fromJson?
      : Except String (Option String)) = .ok f.menu_permission := by
    cases f.menu_permission <;> rfl
  have tile : (Option.elim (f.tile_permission.map toJson) (pure none) fromJson?
      : Except String (Option String)) = .ok f.tile_permission := by
    cases f.tile_permission <;> rfl
  have original : (Option.elim (f.original.map toJson) (pure none) fromJson?
      : Except String (Option OriginalFacts)) = .ok f.original := by
    cases f.original with
    | none => rfl
    | some w =>
      show (fromJson? (toJson w) : Except String (Option OriginalFacts)) = .ok (some w)
      have hw : (fromJson? (toJson w) : Except String (Option OriginalFacts))
          = some <$> (fromJson? (toJson w) : Except String OriginalFacts) := rfl
      rw [hw, OriginalFacts_roundtrip]
      rfl
  rw [toJson_item]
  unfold fromJson? instFromJsonItemFacts
  simp only [getUuid, Lean.Json.getObjValAs?, getObjValD_mkObj _ hd, getOptD_mkObj _ hd,
    l_id, l_type, l_author, l_pub, l_kind, l_used, l_host, l_owned, l_perm, l_menu, l_target,
    l_original, l_tile, l_active, flag, menu, tile, original, Option.getD_some]
  obtain ⟨id, item_type, author_id, published, kind, u, h, t, o, m, tv, w, tp, aa⟩ := f
  simp only at h0 h1 ⊢
  simp only [Option.elim_some, string_roundtrip, bool_roundtrip, int_roundtrip, ok_bind, h0, h1]
  rfl

@[simp] private theorem stage_roundtrip (s : StageFacts) : fromJson? (toJson s) = .ok s := by
  cases s with
  | Missing => rfl
  | OfAnotherSite => rfl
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

private def factsPairs (f : AccessFacts) : List (String × Lean.Json) := [
    ("operation", toJson f.operation),
    ("viewer", toJson f.viewer),
    ("item", toJson f.item),
    ("stage", toJson f.stage),
    ("groups", toJson f.groups),
    ("plugins", toJson f.plugins)]

private theorem factsPairs_distinct (f : AccessFacts) :
    (factsPairs f).Pairwise (fun a b => ¬ compare a.1 b.1 = .eq) := by
  have h : ((factsPairs f).map Prod.fst).Pairwise (fun a b => ¬ compare a b = .eq) := by
    simp only [factsPairs, List.map_cons, List.map_nil]
    decide
  rwa [List.pairwise_map] at h

theorem facts_roundtrip (f : AccessFacts)
    (h0 : canonicalUuid f.viewer.id = .ok f.viewer.id)
    (h1 : canonicalUuid f.item.id = .ok f.item.id)
    (h2 : canonicalUuid f.item.author_id = .ok f.item.author_id)
    : fromJson? (toJson f) = .ok f := by
  have hd := factsPairs_distinct f
  have e : toJson f = Lean.Json.mkObj (factsPairs f) := rfl
  -- The item's facts are decoded by their own theorem, never unfolded here.
  have hi := ItemFacts_roundtrip f.item h1 h2
  have hv := ViewerFacts_roundtrip f.viewer h0
  rw [e]
  unfold fromJson? instFromJsonAccessFacts
  simp only [Lean.Json.getObjValAs?, getObjValD_mkObj _ hd]
  simp only [factsPairs, List.lookup_cons, String.reduceBEq, Option.getD_some]
  simp only [string_roundtrip, hv, hi, stage_roundtrip, groups_roundtrip,
    list_roundtrip PluginVerdict_roundtrip, ok_bind]
  rfl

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
