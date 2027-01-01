## Administrators and site owners need a second factor

**Who this affects:** every site. After the upgrade every account that holds a
role with the every permission setting (the network's `administrator` role, and
any other role you gave that setting) or a hosted site's `owner` role is asked
for a second factor at its next sign in: its authenticator app's code, or its
passkey. One that has neither signs in to the pages that set one up, and reaches
nothing else until it has. People signed in now are not affected until they sign
in again. Ordinary members are not asked: `authenticated`, on the network and on
every site, stays as it was, and so does every other role you have. Every role
made from now on requires a second factor unless whoever makes it unticks the box.

**Before you upgrade:**

- Set `ENCRYPTION_KEY` on every server, the same value on each: 32 bytes as 64
  hex characters, for example `openssl rand -hex 32`. Keep a copy where you keep
  your other secrets. Without it nobody can set up an authenticator app, only a
  passkey, which works over HTTPS or on `localhost`. On a server where neither
  can be set up the second factor that came by default is not asked for, so
  nobody is locked out, and the status report, a message on every admin page and
  a warning in the log at startup say so until it is fixed. That exemption is
  this release's alone: a server still on the previous release during a rolling
  upgrade, or rolled back to it, asks for the factor with nothing to set up, so
  set the key before the first server upgrades.
- A script that signs in at `POST /user/login/json` as an administrator or a site
  owner now gets the answer of a held account: 200 with `required_action` and
  `location`, and 403 `second_factor_setup_required` on every other request of
  that session. Give the account a second factor, or move the script to an API
  token, which is never held.
- A script that makes roles with an API token and deletes them again can no longer
  delete them: a new role requires a second factor, and only an administrator at
  the role's form in a browser deletes such a role, or unticks its box so that the
  script can.

**How to get back in from the shell:** an administrator without a factor is held,
not refused, and sets one up after signing in. One who lost the phone or the only
passkey: `trovato user reset-second-factor <username>` (add `--passkeys` for a
passkey, and `--site <site>` for a site's own account), then the password.

**How to turn it off:** untick **Requires a second factor** on the role's form at
`/admin/people/roles`. From the shell: `trovato config export`, write
`requires_second_factor: false` in the role's `role.<id>.yml`, and
`trovato config import`; it stays off at every later import. A hosted site's own
roles are not in the config files: its owner unticks the box on the site.
