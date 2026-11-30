An account can now carry a display name, separate from the name it signs in
with. Set it on the admin "Edit user" form, on your own account form, with
`trovato user create --display-name`, or in an imported `user` record, and it
replaces the login name everywhere the site names a person to a reader: an
item's byline, a comment's author, an RSS or Atom feed entry's author, and
the "Logged in as" greeting in the navigation. The login name is unchanged
and stays what signs an account in, what admin lists and search show, and
what a profile page's address is built from. Leaving the field blank keeps
every account showing exactly as it did before.
