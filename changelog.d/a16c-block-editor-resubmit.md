The first click on Save did nothing on any form with a Blocks field, such as a
conference. The block editor holds the submission until each editor has written
its blocks, then submits again with `requestSubmit()` and the button that was
pressed (#371). It did that in the promise callback, and an editor's save can
settle in a microtask that runs while the first submission is still being
dispatched. The browser drops a `requestSubmit()` made then without a word,
because the form is still firing its submission events, so nothing was sent
until a second click. The resubmission now waits for a task of its own.

The Moderated content list's Edit link went to the front-end `/item/{id}/edit`
form, which answers a save with JSON, so an editor who published a draft from
that list landed on a JSON document instead of a page. It goes to the admin edit
form, which opens the draft and answers with the content list and a message.
