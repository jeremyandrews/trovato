The site now sets its own password policy at
`/admin/config/people/security` (`administer site`): a minimum length
(characters, not bytes; default 12, never below 8), which character classes
are required (lowercase, uppercase, digit, symbol, each off by default),
and a maximum age in days (0 means none). The policy is enforced everywhere
a password is set: registration, a self-service password change, password
reset, account recovery, the admin "Add user" and "Edit user" forms, the
installer, `trovato install` andWhen a maximum age is set, it counts from when the account's password was
last set or changed. Only an account with no recorded time (every password
last set before this upgrade) counts from the moment the rule was switched
on instead. A password sign in that finds the password past that age lands
on the profile page's change password form with a notice, whatever page it
asked for, and no other page is reachable (a browser is redirected there; an
API or JSON caller gets a 403) until the password is changed to a different
one. The gate behind this is one session layer with an ordered list of
required actions, so a later action is one more entry in it.

unt whose
password predates that, so turning the rule on does not force every
existing account to change its password at once. A password login that
finds the account's password past that age lands on the profile page's
change-password form with a notice, and no other page is reachable (a
browser is redirected there; an API or JSON caller gets a 403) until the
password is changed.

Saving the policy is recorded in the security log as
`password.policy_changed`.
