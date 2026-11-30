The site now sets its own password policy at
`/admin/config/people/security` (`administer site`): a minimum length
(characters, not bytes; default 12, never below 8), which character classes
are required (lowercase, uppercase, digit, symbol, each off by default),
and a maximum age in days (0 means none). The policy is enforced everywhere
a password is set: registration, a self-service password change, password
reset, account recovery, the admin "Add user" and "Edit user" forms, and
`trovato user reset-password`.

When a maximum age is set, it starts counting from when a password is
changed, or from the moment the setting was switched on for an account whose
password predates that, so turning the rule on does not force every
existing account to change its password at once. A password login that
finds the account's password past that age lands on the profile page's
change-password form with a notice, and no other page is reachable (a
browser is redirected there; an API or JSON caller gets a 403) until the
password is changed.

Saving the policy is recorded in the security log as
`password.policy_changed`.
