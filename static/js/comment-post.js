/**
 * Comment posting, as a progressive enhancement.
 *
 * The form works without this file: it posts form-encoded with the CSRF token in
 * a hidden `_token` input (the forms pipeline's `comment_form`), and the route
 * redirects back to the item. What this
 * adds is posting JSON with the `X-CSRF-Token` header instead, so the page does
 * not reload and the reader is told what happened to their comment in place —
 * including the case where the site holds comments for review.
 *
 * On any failure it falls back to submitting the form normally, so a reader is
 * never left with a comment that went nowhere.
 */
(function () {
    'use strict';

    var form = document.querySelector('[data-comment-form]');
    if (!form || !window.Trovato) {
        return;
    }

    var status = form.querySelector('[data-comment-status]');
    // Without the page's token there is nothing to send in the header, so
    // leave the plain form submission alone.
    if (!Trovato.csrfToken()) {
        return;
    }

    function say(message) {
        if (status) {
            status.textContent = message;
        }
    }

    // A form that asks for the fields its comment type adds is posted by the
    // browser: the server reads each of them by its kind, and shows the form
    // again with what is wrong beside each.
    if (form.getAttribute('data-comment-fields') !== null) {
        return;
    }

    form.addEventListener('submit', function (event) {
        // Preview is a page of its own (the reply page with the comment shown
        // above the form), so its button posts the form normally.
        if (event.submitter && event.submitter.name === 'preview') {
            return;
        }
        var body = form.querySelector('[name="body"]');
        var subject = form.querySelector('[name="subject"]');
        var parent = form.querySelector('[name="parent_id"]');
        // A comment needs a subject or a body. With neither, post the form
        // normally, so the page comes back saying so.
        var bodyText = body ? body.value : '';
        var subjectText = subject ? subject.value : '';
        if (!bodyText.trim() && !subjectText.trim()) {
            return;
        }

        event.preventDefault();

        var payload = { body: bodyText };
        if (subjectText.trim()) {
            payload.subject = subjectText;
        }
        if (parent && parent.value) {
            payload.parent_id = parent.value;
        }

        var button = form.querySelector('button[name="op"]');
        if (button) {
            button.disabled = true;
        }
        say('Posting…');

        Trovato.fetchJson(form.getAttribute('action'), { method: 'POST', json: payload })
            .then(function (comment) {
                // 2 is CommentStatus::Pending — the comment is stored but held.
                if (comment && comment.status === 2) {
                    form.reset();
                    say('Your comment was submitted and is awaiting review.');
                    return;
                }
                // Published: go to the comment, on the page of the thread that
                // holds it, with the confirmation the page shows for a posted
                // comment. A bare reload lost both: the message is keyed on
                // ?comment=posted, and the new comment may be on another page.
                window.location.assign(
                    '/comment/' + encodeURIComponent(comment.id) + '?comment=posted'
                );
            })
            .catch(function () {
                // Hand the submission back to the browser rather than losing it.
                say('');
                if (button) {
                    button.disabled = false;
                }
                form.submit();
            });
    });
})();
