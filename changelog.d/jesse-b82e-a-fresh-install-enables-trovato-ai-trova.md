**Behavior change, for new installs only:** a fresh install now turns on
`trovato_ai`, `trovato_spam`, `trovato_captcha` and `trovato_search`, and
leaves `trovato_oauth2` off. A plugin's `default_enabled` decides only the
first time a site discovers it, so an existing site keeps every plugin's status
as it is. Each of the four is harmless with nothing configured: the AI plugin
changes nothing without an AI provider, the captcha checks nothing without a
Turnstile key (and still draws no widget), and the first cron run builds the
Pagefind search index with no manual step. OAuth2 ships off, and while it is
off its `/oauth/*` routes answer 404; turn it on with
`trovato plugin enable trovato_oauth2` to let MCP clients connect by address.
Name a plugin in `DISABLED_PLUGINS` before the first start to keep it off.

`trovato_spam` could not classify a comment at all. It asked for the
`moderation` AI operation, which the kernel refuses before it looks for a
provider, so every job failed, retried and was dead lettered whatever the site
had configured. It now sends an ordinary chat request to the provider the site
names for Chat, and sends no temperature, which current Anthropic models refuse
with a 400. With no AI provider configured, a comment's classification job
finishes on its first attempt and leaves the comment in the status the site
gives new comments, so a site with the plugin on and no provider gets no dead
letter queue full of comments; every other failure is still retried. A
verdict now moves only the comment it was reached about: a comment edited
after it was queued, or one a moderator approved while it waited, keeps the
status a person gave it.

The `ai-request` host function now answers `ERR_AI_REQUEST_FAILED`, which a
plugin retries, when the kernel cannot read the AI settings, rather than
`ERR_AI_NO_PROVIDER`, which a plugin may take as a reason to skip its work.

Every user facing plugin has a page under `docs/plugins/`, with an index at
`docs/plugins/README.md` saying what each does, whether a new site has it on,
how to configure it and what it does before it is configured. `INSTALL.md`
says what a first run enables, lists the plugins that are on and off by
default, and no longer mentions a `plugins-disabled/` directory. The tutorial's
CAPTCHA, spam and OAuth2 lines say what the new defaults are.
