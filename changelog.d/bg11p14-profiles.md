Every person's account has one profile item, made and deleted with the account; an upgrade makes one for each existing account.

**Breaking:** the name `profile` is the kernel's own for item types and group types, and the upgrade stops at a site's own type of that name. `UPGRADING.md` says how to find and rename one first.

The profile type starts with six notification preferences, and a site that adds fields to it changes only its own.

Only the person and holders of `administer users` see a profile's fields for now. A listing cannot show, filter or sort by them for anyone else. The tool report and the audit log keep the id of a changed profile and no word of it, and a proposal to change one is shown to who asked for it and to those who may both apply proposals and administer accounts, and goes with the profile.

The data a person can download includes their profile.

Blocking an account, or opening it again, refreshes the cached pages that list profiles.

Until every server runs the new build, do not create a site for an existing account and do not import user deletions (`UPGRADING.md`).
