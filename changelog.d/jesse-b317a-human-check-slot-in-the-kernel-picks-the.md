The `form.human_check` provider slot (`SLOT_FORM_HUMAN_CHECK`, mode `one`, `builtin` by default): a plugin chosen for it describes a challenge widget and verifies its token through `tap_slot_form_human_check`.

An anonymous visitor's submission of a marked form (registration, password reset request and the contact form by default, or the ids in `HUMAN_CHECK_FORMS`) is accepted only when the provider answers `pass`; `comment_form` is on the default list but guards nothing yet, since anonymous visitors cannot comment; signed in viewers are never challenged, and sign in is left out because its lockout already limits guessing.

The widget is rendered by the kernel from a description it validates (one `https` script, a `div` with `class` and `data-*` attributes, a token field of `[A-Za-z0-9_-]` naming none of the form's own inputs), after every form alteration, above the form's button.

A refused description, `fail`, `error`, a trap, a timeout or an unreadable answer refuses the submission, with the refusal shown beside the widget.

The JSON registration, password reset request, set-password and sign in endpoints ask for the same check when their form is marked, with the token in the body under the provider's field, and never of a caller the session signs in.

The provider's sources are added once at startup to `script-src`, `frame-src` (created as `'self'` plus them) and `connect-src` through `SecurityHeaders::with_sources`, which takes bare `https` origins only; with `builtin` the policy is byte for byte unchanged.

The SDK gains `HumanCheckRequest`, `HumanCheckDescription` and `HumanCheckVerdict`, and the test provider `plugins/test_human_check`; the operator's page is `docs/deployment/human-check-slot.md`.
