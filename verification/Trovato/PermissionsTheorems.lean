import Trovato.Permissions

/-!
# What the permission model guarantees

Theorems about `Trovato.Permissions`, the model of the Rust
`permission_model.rs` (B402). Each is proven by the Lean kernel from the
definitions in `Trovato/Permissions.lean`; the differential test
(`crates/kernel/tests/permission_lean_differential_test.rs`) checks that the
Rust functions give the same answers as the model on generated principals,
role grants and scopes. `verification/README.md` says each in plain words.
-/

namespace Trovato.Permissions
open Principal

/-! ## Lemmas -/

theorem mem_roleUnion {p : Principal} {g : RoleGrants} {perm : String} :
    perm ∈ roleUnion p g ↔ ∃ r ∈ p.roles, perm ∈ grantsOf g r := by
  simp [roleUnion]

theorem mem_effective {p : Principal} {g : RoleGrants} {perm : String} :
    perm ∈ effectivePermissions p g ↔ perm ∈ roleUnion p g ∧ p.inScope perm = true := by
  simp [effectivePermissions, Principal.effectivePermissions, roleUnion]

/-- `may`, unfolded into its three cases. -/
theorem may_eq (p : Principal) (g : RoleGrants) (perm : String) :
    may p g perm =
      if p.isAdmin then true
      else if p.inScope perm = false then false
      else if p.isAdminKind then true
      else decide (perm ∈ roleUnion p g) := by
  unfold may allows
  cases hk : p.kind <;> cases ha : p.isAdmin <;> cases hs : p.inScope perm <;>
    simp_all [isAdminKind, Principal.effectivePermissions, roleUnion]

theorem may_of_not_adminKind {p : Principal} {g : RoleGrants} {perm : String}
    (h : p.isAdminKind = false) :
    may p g perm = true ↔ perm ∈ roleUnion p g ∧ p.inScope perm = true := by
  have ha : p.isAdmin = false := by simp [isAdmin, h]
  rw [may_eq]; cases hs : p.inScope perm <;> simp [ha, h]

theorem may_of_adminKind_restricted {p : Principal} {g : RoleGrants} {perm : String}
    (hk : p.isAdminKind = true) (ha : p.isAdmin = false) :
    may p g perm = p.inScope perm := by
  rw [may_eq]; cases hs : p.inScope perm <;> simp [ha, hk]

theorem inScope_none {k : Kind} {perm : String} : (Principal.mk k none).inScope perm = true := rfl

theorem ceilingOf_mono {s s' : List Scope} (sub : ∀ x ∈ s', x ∈ s) {c' : Scope}
    (h : ceilingOf s' = some c') : ∃ c, ceilingOf s = some c ∧ c'.rank ≤ c.rank := by
  unfold ceilingOf at h ⊢
  by_cases f' : Scope.Full ∈ s'
  · have f := sub _ f'
    simp [f', f] at h ⊢; subst h; simp [Scope.rank]
  · by_cases w' : Scope.ContentWrite ∈ s'
    · have w := sub _ w'
      simp [f', w'] at h; subst h
      by_cases f : Scope.Full ∈ s <;> simp [f, w, Scope.rank]
    · by_cases r' : Scope.ContentRead ∈ s'
      · have r := sub _ r'
        simp [f', w', r'] at h; subst h
        by_cases f : Scope.Full ∈ s <;> by_cases w : Scope.ContentWrite ∈ s <;>
          simp [f, w, r, Scope.rank]
      · simp [f', w', r'] at h

theorem scopeGrants_mono {c c' : Scope} (h : c'.rank ≤ c.rank) {perm : String}
    (g : scopeGrants c' perm = true) : scopeGrants c perm = true := by
  unfold scopeGrants at *; simp at *; omega

/-- The token `narrow` is no wider than the token `wide`: whatever ceiling
`narrow` reaches, `wide` reaches one at least as high (`Scope.rank`, the order
`scope_grants` reads). Dropping scopes from a list is one way to narrow
(`noWider_of_sub`); replacing a scope with a lower one, `content:write` with
`content:read` or `full` with `content:write`, is another. -/
def noWider (narrow wide : List Scope) : Prop :=
  ∀ c', ceilingOf narrow = some c' → ∃ c, ceilingOf wide = some c ∧ c'.rank ≤ c.rank

theorem noWider_of_sub {s s' : List Scope} (sub : ∀ x ∈ s', x ∈ s) : noWider s' s :=
  fun _ h => ceilingOf_mono sub h

/-- A narrower token's scope is within the wider one's. -/
theorem inScope_mono_ceiling {k : Kind} {s s' : List Scope} (le : noWider s' s) {perm : String}
    (h : (Principal.mk k (some s')).inScope perm = true) :
    (Principal.mk k (some s)).inScope perm = true := by
  simp only [inScope, ceiling, Option.bind] at h ⊢
  cases hc' : ceilingOf s' with
  | none => simp [hc'] at h
  | some c' =>
    obtain ⟨c, hc, hle⟩ := le c' hc'
    simp [hc'] at h; simp [hc]; exact scopeGrants_mono hle h

theorem inScope_mono {k : Kind} {s s' : List Scope} (sub : ∀ x ∈ s', x ∈ s) {perm : String}
    (h : (Principal.mk k (some s')).inScope perm = true) :
    (Principal.mk k (some s)).inScope perm = true :=
  inScope_mono_ceiling (noWider_of_sub sub) h

theorem ceilingOf_full_mono {s s' : List Scope} (le : noWider s' s)
    (h : ceilingOf s' = some .Full) : ceilingOf s = some .Full := by
  obtain ⟨c, hc, hle⟩ := le _ h
  cases c <;> simp_all [Scope.rank]

theorem isAdmin_mono_ceiling {k : Kind} {s s' : List Scope} (le : noWider s' s)
    (h : (Principal.mk k (some s')).isAdmin = true) : (Principal.mk k (some s)).isAdmin = true := by
  simp only [isAdmin, unrestricted, ceiling, isAdminKind, Option.isNone, Option.bind,
    Bool.and_eq_true, Bool.or_eq_true, beq_iff_eq] at h ⊢
  refine ⟨h.1, Or.inr ?_⟩
  rcases h.2 with h2 | h2
  · simp at h2
  · exact ceilingOf_full_mono le h2


theorem adminKind_of_isAdmin {p : Principal} (h : p.isAdmin = true) : p.isAdminKind = true := by
  simp [isAdmin] at h; exact h.1

/-- No token at all is the widest scope. -/
theorem isAdmin_session {k : Kind} {s : List Scope}
    (h : (Principal.mk k (some s)).isAdmin = true) : (Principal.mk k none).isAdmin = true := by
  simp [isAdmin, unrestricted, isAdminKind] at h ⊢; exact h.1

/-! ## Theorem 1: never more than roles intersected with scope -/

/-- A token holder's effective permissions are only what its roles grant and its scope allows, and it may do nothing beyond that except through a named administrator bypass. -/
theorem token_holder_never_exceeds_roles_and_scope (p : Principal) (g : RoleGrants)
    (scopes : List Scope) (token : p.token = some scopes) (perm : String) :
    (perm ∈ effectivePermissions p g → perm ∈ roleUnion p g ∧ p.inScope perm = true)
    ∧ (may p g perm = true →
        (perm ∈ roleUnion p g ∧ p.inScope perm = true) ∨ namedBypass p perm) := by
  have _ := token
  refine ⟨fun h => ?_, fun h => ?_⟩
  · -- From the definitions, not through `mem_effective`, so a change that
    -- lets a token keep a permission fails here by name.
    simp only [effectivePermissions, Principal.effectivePermissions, roleUnion,
      List.mem_filter] at h ⊢
    exact h
  cases hk : p.isAdminKind
  · exact Or.inl ((may_of_not_adminKind hk).mp h)
  · cases ha : p.isAdmin
    · rw [may_of_adminKind_restricted hk ha] at h
      exact Or.inr (Or.inr ⟨hk, h⟩)
    · exact Or.inr (Or.inl ha)

/-- Every principal, token or not, holds as effective permissions only what its roles grant and its scope allows. -/
theorem effective_is_roles_and_scope (p : Principal) (g : RoleGrants) (perm : String) :
    perm ∈ effectivePermissions p g ↔ perm ∈ roleUnion p g ∧ p.inScope perm = true :=
  mem_effective

/-- A token holder that is not an administrator may do exactly what its roles grant within its scope. -/
theorem token_user_may_iff_roles_and_scope (p : Principal) (g : RoleGrants)
    (notAdmin : p.isAdminKind = false) (perm : String) :
    may p g perm = true ↔ perm ∈ roleUnion p g ∧ p.inScope perm = true :=
  may_of_not_adminKind notAdmin

/-! ## Theorem 2: only what is configured -/

/-- Every permission any principal holds, the anonymous visitor included, comes from a grant the site configured for one of its own roles, or from a named administrator bypass. -/
theorem only_configured (p : Principal) (g : RoleGrants) (perm : String)
    (h : may p g perm = true) :
    (∃ r ∈ p.roles, perm ∈ grantsOf g r) ∨ namedBypass p perm := by
  cases hk : p.isAdminKind
  · exact Or.inl (mem_roleUnion.mp ((may_of_not_adminKind hk).mp h).1)
  · cases ha : p.isAdmin
    · rw [may_of_adminKind_restricted hk ha] at h
      exact Or.inr (Or.inr ⟨hk, h⟩)
    · exact Or.inr (Or.inl ha)

/-- What a principal may do depends only on the grants of its own roles: a grant configured for any other role, or for no role, never adds or removes a permission. -/
theorem may_reads_only_own_roles (p : Principal) (g g' : RoleGrants)
    (same : ∀ r ∈ p.roles, grantsOf g r = grantsOf g' r) (perm : String) :
    may p g perm = may p g' perm := by
  have hu : perm ∈ roleUnion p g ↔ perm ∈ roleUnion p g' := by
    simp only [mem_roleUnion]
    constructor
    · rintro ⟨r, hr, hp⟩; exact ⟨r, hr, (same r hr) ▸ hp⟩
    · rintro ⟨r, hr, hp⟩; exact ⟨r, hr, (same r hr).symm ▸ hp⟩
  rw [may_eq, may_eq]; simp only [hu]

/-- The anonymous visitor holds the anonymous role and nothing else. -/
theorem anonymous_roles (t : Option (List Scope)) :
    (Principal.mk .Anonymous t).roles = [ANONYMOUS_ROLE_ID] := rfl

/-- A signed in user, administrator or not, never holds the anonymous role's grants. -/
theorem signed_in_never_holds_anonymous_role (p : Principal)
    (signedIn : (∃ rs, p.kind = .User rs) ∨ (∃ rs, p.kind = .Admin rs)) :
    ANONYMOUS_ROLE_ID ∉ p.roles := by
  rcases signedIn with ⟨rs, h⟩ | ⟨rs, h⟩ <;> simp [roles, h]

/-- The anonymous visitor may do exactly what the site configured for the anonymous role, within its token's scope when it carries one: any permission, writes included, and nothing else. -/
theorem anonymous_holds_exactly_its_role (t : Option (List Scope)) (g : RoleGrants) (perm : String) :
    may ⟨.Anonymous, t⟩ g perm = true ↔
      perm ∈ grantsOf g ANONYMOUS_ROLE_ID ∧ (Principal.mk .Anonymous t).inScope perm = true := by
  rw [may_of_not_adminKind rfl]; simp [roleUnion, roles]

/-- Without a token, the anonymous visitor holds exactly the anonymous role's configured grants, writes included. -/
theorem anonymous_session_holds_exactly_its_role (g : RoleGrants) (perm : String) :
    may ⟨.Anonymous, none⟩ g perm = true ↔ perm ∈ grantsOf g ANONYMOUS_ROLE_ID := by
  rw [anonymous_holds_exactly_its_role]; simp [inScope]

/-- A write the anonymous visitor holds, by the repository's write classification, is one the site configured for the anonymous role; when that role is configured with no write, the visitor holds none. -/
theorem anonymous_writes_only_from_its_role (t : Option (List Scope)) (g : RoleGrants)
    (declared : List String) (perm : String) (write : isWritePermission perm declared = true) :
    (may ⟨.Anonymous, t⟩ g perm = true → perm ∈ grantsOf g ANONYMOUS_ROLE_ID)
    ∧ ((∀ q ∈ grantsOf g ANONYMOUS_ROLE_ID, isWritePermission q declared = false) →
        may ⟨.Anonymous, t⟩ g perm = false) := by
  refine ⟨fun h => ((anonymous_holds_exactly_its_role t g perm).mp h).1, fun none => ?_⟩
  cases h : may ⟨.Anonymous, t⟩ g perm
  · rfl
  · have := none _ ((anonymous_holds_exactly_its_role t g perm).mp h).1
    simp_all

/-! ## Theorem 3: the bypasses -/

/-- The one access bypass belongs to an administrator with no token or a `full` one, and to no other principal. -/
theorem bypass_only_admin (p : Principal) :
    p.bypassesAccess = true ↔
      (∃ rs, p.kind = .Admin rs) ∧ (p.token = none ∨ p.ceiling = some .Full) := by
  unfold bypassesAccess isAdmin isAdminKind unrestricted
  cases hk : p.kind <;> cases ht : p.token <;> simp

/-- The background principal bypasses nothing: it may do exactly what its roles grant (within a token's scope, were it ever given one). -/
theorem background_has_no_bypass (p : Principal) (g : RoleGrants) (bg : p.isBackground = true)
    (perm : String) :
    p.bypassesAccess = false ∧ (may p g perm = true ↔ perm ∈ effectivePermissions p g) := by
  have hk : p.isAdminKind = false := by
    unfold isBackground at bg; unfold isAdminKind; split <;> simp_all
  refine ⟨by simp [bypassesAccess, isAdmin, hk], ?_⟩
  rw [may_of_not_adminKind hk, mem_effective]

/-- Every principal that is not an administrator may do exactly what is in its effective permissions: no bypass reaches it. -/
theorem no_bypass_outside_admin (p : Principal) (g : RoleGrants) (notAdmin : p.isAdminKind = false)
    (perm : String) : may p g perm = true ↔ perm ∈ effectivePermissions p g := by
  rw [may_of_not_adminKind notAdmin, mem_effective]

/-- An administrator through a token narrower than `full` has no bypass: it may do what that scope grants and nothing more. -/
theorem narrow_admin_holds_only_its_scope (rs : List RoleId) (scopes : List Scope)
    (notFull : ceilingOf scopes ≠ some .Full) (g : RoleGrants) (perm : String) :
    (Principal.mk (.Admin rs) (some scopes)).bypassesAccess = false
    ∧ may ⟨.Admin rs, some scopes⟩ g perm = (Principal.mk (.Admin rs) (some scopes)).inScope perm := by
  have ha : (Principal.mk (.Admin rs) (some scopes)).isAdmin = false := by
    simp [isAdmin, isAdminKind, unrestricted, ceiling, notFull]
  exact ⟨ha, may_of_adminKind_restricted rfl ha⟩

/-- An administrator with its bypass in force may do everything. -/
theorem admin_bypass_allows (p : Principal) (g : RoleGrants) (h : p.bypassesAccess = true)
    (perm : String) : may p g perm = true := by
  simp [may_eq, show p.isAdmin = true from h]

/-! ## Theorem 4: narrowing a scope is monotone -/

/-- A narrower token, one whose ceiling is no higher than a wider token's, never yields more: its effective permissions are among the wider's, and whatever it may do, the wider may do. -/
theorem narrower_ceiling_never_more (k : Kind) (g : RoleGrants) (wide narrow : List Scope)
    (le : noWider narrow wide) (perm : String) :
    (perm ∈ effectivePermissions ⟨k, some narrow⟩ g → perm ∈ effectivePermissions ⟨k, some wide⟩ g)
    ∧ (may ⟨k, some narrow⟩ g perm = true → may ⟨k, some wide⟩ g perm = true) := by
  have same : roleUnion ⟨k, some narrow⟩ g = roleUnion ⟨k, some wide⟩ g := rfl
  refine ⟨fun h => ?_, fun h => ?_⟩
  · rw [mem_effective] at h ⊢; rw [← same]; exact ⟨h.1, inScope_mono_ceiling le h.2⟩
  · cases hw : (Principal.mk k (some wide)).isAdmin
    · have hn : (Principal.mk k (some narrow)).isAdmin = false := by
        cases hn : (Principal.mk k (some narrow)).isAdmin
        · rfl
        · rw [isAdmin_mono_ceiling le hn] at hw; cases hw
      have kind : (Principal.mk k (some narrow)).isAdminKind
          = (Principal.mk k (some wide)).isAdminKind := rfl
      rw [may_eq] at h ⊢
      simp only [hn, hw, Bool.false_eq_true, ite_false] at h ⊢
      cases hs : (Principal.mk k (some narrow)).inScope perm
      · simp [hs] at h
      · have hs' := inScope_mono_ceiling le hs
        simp only [hs, hs', Bool.true_eq_false, ite_false] at h ⊢
        rw [← kind, ← same]; exact h
    · simp [may_eq, hw]

/-- A narrower token, one whose scopes are all among a wider token's, never yields more: its effective permissions are among the wider's, and whatever it may do, the wider may do. -/
theorem narrower_scope_never_more (k : Kind) (g : RoleGrants) (wide narrow : List Scope)
    (sub : ∀ s ∈ narrow, s ∈ wide) (perm : String) :
    (perm ∈ effectivePermissions ⟨k, some narrow⟩ g → perm ∈ effectivePermissions ⟨k, some wide⟩ g)
    ∧ (may ⟨k, some narrow⟩ g perm = true → may ⟨k, some wide⟩ g perm = true) :=
  narrower_ceiling_never_more k g wide narrow (noWider_of_sub sub) perm

/-- Replacing a scope with a lower one narrows: `content:read` is no wider than `content:write`, and `content:write` no wider than `full`. -/
theorem lower_scope_noWider :
    noWider [.ContentRead] [.ContentWrite] ∧ noWider [.ContentWrite] [.Full] := by
  constructor <;> intro c' h <;> simp [ceilingOf] at h <;> subst h <;> simp [ceilingOf, Scope.rank]

/-- Any token yields no more than the same principal acting without one. -/
theorem token_never_widens_session (k : Kind) (g : RoleGrants) (scopes : List Scope) (perm : String) :
    (perm ∈ effectivePermissions ⟨k, some scopes⟩ g → perm ∈ effectivePermissions ⟨k, none⟩ g)
    ∧ (may ⟨k, some scopes⟩ g perm = true → may ⟨k, none⟩ g perm = true) := by
  have same : roleUnion ⟨k, some scopes⟩ g = roleUnion ⟨k, none⟩ g := rfl
  refine ⟨fun h => ?_, fun h => ?_⟩
  · rw [mem_effective] at h ⊢; rw [← same]; exact ⟨h.1, inScope_none⟩
  · cases hw : (Principal.mk k none).isAdmin
    · have hn : (Principal.mk k (some scopes)).isAdmin = false := by
        cases hn : (Principal.mk k (some scopes)).isAdmin
        · rfl
        · rw [isAdmin_session hn] at hw; cases hw
      have kind : (Principal.mk k (some scopes)).isAdminKind = (Principal.mk k none).isAdminKind := rfl
      rw [may_eq] at h ⊢
      simp only [hn, hw, Bool.false_eq_true, ite_false] at h ⊢
      cases hs : (Principal.mk k (some scopes)).inScope perm
      · simp [hs] at h
      · simp only [hs, inScope_none, Bool.true_eq_false, ite_false] at h ⊢
        rw [← kind, ← same]; exact h
    · simp [may_eq, hw]

/-! ## The set the access model reads -/

/-- The role grants a principal may use are exactly its effective permissions. -/
theorem mem_heldPermissions (p : Principal) (g : RoleGrants) (perm : String) :
    perm ∈ heldPermissions p g ↔ perm ∈ effectivePermissions p g := by
  simp only [heldPermissions, List.mem_filter, mem_effective]
  constructor
  · rintro ⟨hu, hm⟩
    refine ⟨hu, ?_⟩
    rw [may_eq] at hm
    cases ha : p.isAdmin
    · cases hs : p.inScope perm
      · simp [ha, hs] at hm
      · rfl
    · -- No token or a `full` one: every permission is in scope.
      simp only [isAdmin, unrestricted, Bool.and_eq_true, Bool.or_eq_true, beq_iff_eq] at ha
      unfold inScope
      rcases ha.2 with h | h
      · cases ht : p.token
        · rfl
        · simp [ht] at h
      · cases ht : p.token
        · rfl
        · simp only [h]; simp [scopeGrants]; cases requiredScope perm <;> simp [Scope.rank]
  · rintro ⟨hu, hs⟩
    refine ⟨hu, ?_⟩
    rw [may_eq]; simp [hs, hu]

end Trovato.Permissions
