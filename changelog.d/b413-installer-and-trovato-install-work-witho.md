The browser installer and `trovato install` accept a first administrator with no email address, as the admin "Add user" form, `trovato user create` and `trovato import` already did (self registration still asks for one); `--admin-mail` is optional and its absence is reported on one line.

`trovato item delete <id>...` deletes items through the kernel's delete, with the same effects as the admin delete button: revisions, comments, URL aliases, search index entry and `tap_item_delete`.
