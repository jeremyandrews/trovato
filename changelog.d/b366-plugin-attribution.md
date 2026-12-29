**Breaking change:** a permission belongs to the plugin that first declared it. Another plugin that declares the name is refused that permission, with the reason in the log and at `/admin/plugins`, also while the owner is disabled or gone. Uninstalling a plugin now takes its permissions from every role and frees their names.

A plugin's log lines carry its real name, whatever name it sends. A message is one line, cut at 8 KB.
