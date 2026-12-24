import Trovato.FieldFilter

/-!
# What the Gather field filter guarantees (B400b)

Theorems about `Trovato.FieldFilter.apply_field_filtering`; see
`Trovato/FieldFilter.lean`. `may name` is the viewer's field access decision on
the item field `name`; every theorem is for a row whose decisions are asked,
as every Item gather row's are: the kernel selects its item's own type beside
it (`Trovato.GatherPaging.Item.accessColumns`).
-/

namespace Trovato.FieldFilter

open Lean (Json)

theorem decision_cons (x : String) (b : Bool) (t : Decisions) (n : String) :
    decision ((x, b) :: t) n = if x == n then some b else decision t n := by
  unfold decision
  rw [List.find?_cons]
  by_cases h : x == n <;> simp [h]

theorem decision_of_mem (may : String → Bool) (names : List String) (n : String) (h : n ∈ names) :
    decision (names.map fun n => (n, may n)) n = some (may n) := by
  induction names with
  | nil => simp at h
  | cons x t ih =>
    rw [List.map_cons, decision_cons]
    by_cases hx : x = n
    · subst hx; simp
    · have hn : n ∈ t := by
        rcases List.mem_cons.mp h with h | h
        · exact absurd h.symm hx
        · exact h
      simp [hx, ih hn]

theorem retain_mem (es : List (String × Json)) (d : Decisions) (p : String × Json)
    (h : p ∈ retainAllowed es d) : p ∈ es ∧ (decision d p.1).getD true = true := by
  simpa [retainAllowed] using h

/-- No field the viewer may not read is left in the nested `fields` object of
a `SELECT item.*` row. -/
theorem star_no_restricted_field (may : String → Bool) (row : Row)
    (field_map : List (String × String)) (whole output_keys : List String) :
    ∀ e ∈ apply_field_filtering may true row true field_map whole output_keys,
      e.1 = "fields" → ∀ es, e.2 = Cell.obj es → ∀ p ∈ es, may p.1 = true := by
  intro e he hk es hes p hp
  simp only [apply_field_filtering, filter_row_fields, ite_true, filterObjects] at he
  rw [List.mem_map] at he
  obtain ⟨⟨k0, c0⟩, hmem, rfl⟩ := he
  cases c0 with
  | other v => simp at hes
  | obj es0 =>
    by_cases hb : (k0 == "fields") = true
    · have hk' : k0 = "fields" := by simpa using hb
      simp only [hb, ite_true, Cell.obj.injEq] at hes
      subst hes
      obtain ⟨hp0, hdec⟩ := retain_mem _ _ p hp
      have hasked : p.1 ∈ askedNames row true field_map whole := by
        simp only [askedNames, ite_true, namesOf, List.mem_flatMap]
        refine ⟨(k0, Cell.obj es0), hmem, ?_⟩
        simp only [hb, ite_true, List.mem_map]
        exact ⟨p, hp0, rfl⟩
      rw [decision_of_mem may _ _ hasked] at hdec
      simpa using hdec
    · have h1 : k0 = "fields" := by simpa [hb] using hk
      simp [h1] at hb

/-- No field the viewer may not read is left in a projection of the whole
`fields` column. -/
theorem whole_no_restricted_field (may : String → Bool) (row : Row)
    (field_map : List (String × String)) (whole output_keys : List String) :
    ∀ w ∈ whole, ∀ e ∈ apply_field_filtering may true row false field_map whole output_keys,
      e.1 = w → ∀ es, e.2 = Cell.obj es → ∀ p ∈ es, may p.1 = true := by
  intro w hw e he hk es hes p hp
  simp only [apply_field_filtering, filter_row_fields, Bool.false_eq_true, ite_false, ite_true,
    List.mem_filter] at he
  obtain ⟨he, _⟩ := he
  simp only [filterObjects] at he
  rw [List.mem_map] at he
  obtain ⟨⟨k0, c0⟩, hmem, rfl⟩ := he
  cases c0 with
  | other v => simp at hes
  | obj es0 =>
    by_cases hb : whole.contains k0 = true
    · have hk' : k0 = w := by simp only at hk; rw [if_pos hb] at hk; exact hk
      subst hk'
      simp only [hb, ite_true, Cell.obj.injEq] at hes
      subst hes
      obtain ⟨hp0, hdec⟩ := retain_mem _ _ p hp
      have hasked : p.1 ∈ askedNames row false field_map whole := by
        simp only [askedNames, Bool.false_eq_true, ite_false, List.mem_append, List.mem_flatMap]
        right
        refine ⟨k0, hw, ?_⟩
        simp only [namesOf, List.mem_flatMap]
        refine ⟨(k0, Cell.obj es0), hmem, ?_⟩
        simp only [beq_self_eq_true, ite_true, List.mem_map]
        exact ⟨p, hp0, rfl⟩
      rw [decision_of_mem may _ _ hasked] at hdec
      simpa using hdec
    · have : k0 = w := by simp only at hk; rw [if_neg hb] at hk; exact hk
      subst this
      exact absurd (List.contains_iff_mem.mpr hw) hb

/-- No explicit `fields.x` projection survives when the viewer may not read
the field `x` (its top level field) names. -/
theorem key_no_restricted_field (may : String → Bool) (row : Row)
    (field_map : List (String × String)) (whole output_keys : List String) :
    ∀ o i, (o, i) ∈ field_map → may i = false →
      ∀ e ∈ apply_field_filtering may true row false field_map whole output_keys, e.1 ≠ o := by
  intro o i hoi hi e he hk
  simp only [apply_field_filtering, filter_row_fields, Bool.false_eq_true, ite_false,
    List.mem_filter, Bool.and_eq_true, Bool.not_eq_true', ite_true] at he
  obtain ⟨_, _, hden⟩ := he
  have hasked : i ∈ askedNames row false field_map whole := by
    simp only [askedNames, Bool.false_eq_true, ite_false, List.mem_append]
    left; exact List.mem_map.mpr ⟨(o, i), hoi, rfl⟩
  have hd := decision_of_mem may _ _ hasked
  have : o ∈ ((field_map.filter fun (x : String × String) =>
      match some (((askedNames row false field_map whole)).map fun n => (n, may n)) with
      | some d => ((decision d x.2).map (!·)).getD false
      | none => false).map (·.1)) := by
    refine List.mem_map.mpr ⟨(o, i), List.mem_filter.mpr ⟨hoi, ?_⟩, rfl⟩
    simp [hd, hi]
  have h2 : (((field_map.filter fun (x : String × String) =>
      match some (((askedNames row false field_map whole)).map fun n => (n, may n)) with
      | some d => ((decision d x.2).map (!·)).getD false
      | none => false).map (·.1)).contains e.1) = true := by
    rw [hk]; exact List.contains_iff_mem.mpr this
  simp_all

/-- Every explicit `fields.x` projection of a gather is in the map the filter
reads, under its key and with its top level field. -/
theorem mem_field_projection_map (fields : List QueryField) (f : QueryField) (hf : f ∈ fields)
    (hp : f.field_name.startsWith "fields." = true) :
    (f.result_key, topField (f.field_name.drop "fields.".length).toString) ∈
      field_projection_map fields := by
  simp only [field_projection_map, List.mem_filterMap]
  exact ⟨f, hf, by simp [hp]⟩

/-- Every projection of the whole `fields` column is in the keys the filter
reads. -/
theorem mem_whole_fields_projection_keys (fields : List QueryField) (f : QueryField)
    (hf : f ∈ fields) (hw : f.field_name = "fields") :
    f.result_key ∈ whole_fields_projection_keys fields := by
  simp only [whole_fields_projection_keys, List.mem_map, List.mem_filter]
  exact ⟨f, ⟨hf, by simp [hw]⟩, rfl⟩

theorem isEmpty_of_mem (fields : List QueryField) (f : QueryField) (hf : f ∈ fields) :
    fields.isEmpty = false := by
  cases fields with
  | nil => simp at hf
  | cons _ _ => rfl

/-- **No restricted field escapes through a gather's explicit key.** For every
`fields.x` projection a gather lists, nested paths and labels included, the
filtered row has no column under its key when the viewer may not read the top
level field it names. -/
theorem gather_key_no_restricted_field (may : String → Bool) (row : Row)
    (fields : List QueryField) (f : QueryField) (hf : f ∈ fields)
    (hp : f.field_name.startsWith "fields." = true)
    (hd : may (topField (f.field_name.drop "fields.".length).toString) = false) :
    ∀ e ∈ filter_gather_row may true fields row, e.1 ≠ f.result_key := by
  unfold filter_gather_row
  rw [isEmpty_of_mem fields f hf]
  exact key_no_restricted_field may row _ _ _ _ _ (mem_field_projection_map fields f hf hp) hd

/-- **No restricted field escapes through a gather's whole `fields`
projection.** For every projection of the whole `fields` column a gather
lists, labelled or not, its object in the filtered row holds only fields the
viewer may read. -/
theorem gather_whole_no_restricted_field (may : String → Bool) (row : Row)
    (fields : List QueryField) (f : QueryField) (hf : f ∈ fields) (hw : f.field_name = "fields") :
    ∀ e ∈ filter_gather_row may true fields row, e.1 = f.result_key →
      ∀ es, e.2 = Cell.obj es → ∀ p ∈ es, may p.1 = true := by
  unfold filter_gather_row
  rw [isEmpty_of_mem fields f hf]
  exact whole_no_restricted_field may row _ _ _ _
    (mem_whole_fields_projection_keys fields f hf hw)

/-- **No restricted field escapes through `SELECT item.*`.** A gather that
lists no fields leaves only fields the viewer may read in a row's `fields`. -/
theorem gather_star_no_restricted_field (may : String → Bool) (row : Row) :
    ∀ e ∈ filter_gather_row may true [] row, e.1 = "fields" →
      ∀ es, e.2 = Cell.obj es → ∀ p ∈ es, may p.1 = true :=
  star_no_restricted_field may row _ _ _

end Trovato.FieldFilter
