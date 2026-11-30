A `full_html` style written with capital letters, such as `COLOR: red` from an
older editor, lost the declaration. CSS property names are case-insensitive,
but the property allowlist matched them exactly. Each property name is now
lowercased before it is checked. The allowlist's documentation, `UPGRADING.md`
and the security review brief also said a kept style could not reach outside
its element. `margin`, `float` and `width` are on the list and can move an
element over the content around it, so the text now says the list keeps
positioning and remote content out, and nothing more.

An account created with no email address could not save its profile. The
profile form required the address of every account, so changing the name or
timezone of such an account was refused for the field it was created without.
The address is now required only of an account that has one.

"Notify user of new account" on an account with no address still minted a
one-time sign in link when no mail transport was configured, because the
check for an address came after the no-transport branch. There is nowhere to
send that link, so it is no longer made.

An address taken by another account, typed with spaces around it on the admin
"Add user" form, passed the duplicate check and failed on the save. The check
compared the untrimmed address while the save wrote the trimmed one. The form
values are now trimmed when they are read, so the check and the save see the
same address and the form answers that the address is in use.
