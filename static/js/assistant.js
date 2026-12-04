/* AI Assistant conversation page: progressive enhancement.
 *
 * The page works without this file. Proposal cards' buttons and Start over
 * submit plain forms with a `_token` field, and the server redirects back to
 * the page. What
 * this adds is the one thing a form cannot do: consume the SSE stream a turn
 * produces, so a tool call and a proposal appear as they happen rather than
 * after a reload.
 *
 * Vanilla, no build step, no dependencies, and it degrades to the server path
 * on any failure. */
(function () {
    'use strict';

    var root = document.querySelector('.assistant');
    if (!root) {
        return;
    }

    var conversationId = root.getAttribute('data-conversation-id');
    var transcript = document.getElementById('assistant-transcript');
    var composer = document.getElementById('assistant-composer');
    var textarea = composer ? composer.querySelector('textarea[name="message"]') : null;
    /* The one form every proposal card's buttons belong to (form=). */
    var proposalFormId = 'assistant_proposal_form';

    /* CSRF tokens are single use. Trovato.fetch sends the page's token and
     * takes the next one from every answer; give that to the plain forms too,
     * so the no-JavaScript fallback of a card does not post a spent one. */
    function syncFormTokens() {
        var fresh = Trovato.csrfToken();
        var inputs = document.querySelectorAll('.assistant input[name="_token"]');
        for (var i = 0; i < inputs.length; i += 1) {
            inputs[i].value = fresh;
        }
    }

    function el(tag, className, text) {
        var node = document.createElement(tag);
        if (className) {
            node.className = className;
        }
        if (text !== undefined && text !== null) {
            node.textContent = text;
        }
        return node;
    }

    function appendEntry(node) {
        transcript.appendChild(node);
        node.scrollIntoView({ block: 'nearest' });
    }

    function addMessage(who, text, variant) {
        var item = el('li', 'assistant-entry assistant-entry--' + variant);
        item.appendChild(el('span', 'assistant-entry__who', who));
        item.appendChild(el('div', 'assistant-entry__text', text));
        appendEntry(item);
        return item;
    }

    function addToolResult(event) {
        var item = el('li', 'assistant-entry assistant-entry--tool' +
            (event.ok ? '' : ' assistant-entry--tool-failed'));
        item.appendChild(el('code', 'assistant-entry__tool', event.tool));
        item.appendChild(el('span', 'assistant-entry__summary', event.summary || ''));
        appendEntry(item);
    }

    function addNote(text) {
        appendEntry(el('li', 'assistant-entry assistant-entry--note', text));
    }

    /* A proposal card, built to match what the server renders, so a reload
     * shows the same thing this did. */
    function addProposal(event) {
        var item = el('li', 'assistant-entry assistant-entry--proposal');
        var card = el('div', 'assistant-proposal assistant-proposal--' + event.risk +
            ' assistant-proposal--proposed');
        card.id = 'proposal-' + event.proposal_id;

        card.appendChild(el('p', 'assistant-proposal__description', event.description));

        var meta = el('p', 'assistant-proposal__meta');
        meta.appendChild(el('code', null, event.tool));
        meta.appendChild(el('span', 'assistant-proposal__risk', event.risk + ' risk'));
        meta.appendChild(el('span', 'assistant-proposal__status', 'proposed'));
        card.appendChild(meta);

        var actions = el('div', 'assistant-proposal__actions');
        if (event.risk === 'high') {
            /* A change that cannot be undone needs the person to say so. */
            var confirmLabel = el('label', 'assistant-proposal__confirm');
            var confirmBox = el('input');
            confirmBox.type = 'checkbox';
            confirmBox.name = 'confirm';
            confirmBox.value = event.proposal_id;
            confirmBox.setAttribute('form', proposalFormId);
            confirmLabel.appendChild(confirmBox);
            var tr = window.trovatoText || function (word) { return word; };
            confirmLabel.appendChild(el('span', null, ' ' + tr('I understand this cannot be undone')));
            actions.appendChild(confirmLabel);
        }
        actions.appendChild(proposalButton(event.proposal_id, 'apply', 'Apply', 'button button--primary'));
        actions.appendChild(proposalButton(event.proposal_id, 'discard', 'Discard', 'button'));
        card.appendChild(actions);

        item.appendChild(card);
        appendEntry(item);
    }

    /* A card's button, joined to the page's proposal form (form=) and posting
     * to its own proposal's address (formaction), as the server renders it. */
    function proposalButton(proposalId, action, label, className) {
        var button = el('button', className, label);
        button.type = 'submit';
        button.setAttribute('form', proposalFormId);
        button.setAttribute('formaction',
            '/api/v1/assistant/' + conversationId + '/proposals/' + proposalId + '/' + action);
        enhanceProposalButton(button);
        return button;
    }

    /* Turn a proposal button into a fetch that updates the card in place.
     * On any failure it falls back to submitting the proposal form for real
     * to the button's address, which is the server path the page ships with. */
    function enhanceProposalButton(button) {
        button.addEventListener('click', function (clickEvent) {
            var form = button.form;
            if (!form) {
                return;
            }
            clickEvent.preventDefault();
            var card = button.closest('.assistant-proposal');
            var actions = button.closest('.assistant-proposal__actions');
            setBusy(actions, true);

            var confirmBox = card && card.querySelector('.assistant-proposal__confirm input');
            var address = button.formAction;
            if (confirmBox && confirmBox.checked) {
                address += '?confirm=1';
            }
            Trovato.fetchJson(address, { method: 'POST' })
                .then(function (body) {
                    syncFormTokens();
                    updateCard(card, body);
                    setBusy(actions, false);
                })
                .catch(function (error) {
                    syncFormTokens();
                    setBusy(actions, false);
                    /* The server answered with a refusal (an unconfirmed high
                     * risk apply, a proposal already decided): say why and
                     * leave the card as it is. */
                    if (error && error.status) {
                        Trovato.showMessage(error.message, 'error');
                        return;
                    }
                    /* Otherwise let the browser do it the plain way: submit()
                     * posts the form without a submit event, to this button's
                     * address. */
                    form.action = button.formAction;
                    form.submit();
                });
        });
    }

    function updateCard(card, body) {
        if (!card || !body || !body.proposal) {
            return;
        }
        /* The server's states, in the words the card has always used: a
         * rejected proposal reads as discarded. */
        var state = body.proposal.state === 'rejected' ? 'discarded' : body.proposal.state;
        card.className = card.className
            .replace(/assistant-proposal--(proposed|applied|discarded|expired|failed)/, '')
            .trim() + ' assistant-proposal--' + state;

        var label = card.querySelector('.assistant-proposal__status');
        if (label) {
            label.textContent = state;
        }
        /* A refused apply leaves the proposal open, so its buttons stay. */
        if (state !== 'proposed') {
            var actions = card.querySelector('.assistant-proposal__actions');
            if (actions) {
                actions.remove();
            }
        }
        var previous = card.querySelector('.assistant-proposal__result');
        if (previous) {
            previous.remove();
        }
        if (body.proposal.outcome) {
            card.appendChild(el('p', 'assistant-proposal__result', body.proposal.outcome));
        }
        if (body.note) {
            addNote(body.note);
        }
    }

    function setBusy(container, busy) {
        if (!container) {
            return;
        }
        var buttons = container.querySelectorAll('button');
        for (var i = 0; i < buttons.length; i += 1) {
            buttons[i].disabled = busy;
        }
    }

    /* Consume one turn's SSE stream.
     *
     * fetch + a reader rather than EventSource, because EventSource cannot send
     * a POST body or a CSRF header. */
    function sendMessage(text) {
        if (!text.trim()) {
            return;
        }
        addMessage('You', text, 'user');
        textarea.value = '';
        root.classList.add('assistant--busy');
        setComposerEnabled(false);

        Trovato.fetch('/api/v1/assistant/' + conversationId + '/message', {
            method: 'POST',
            json: { message: text }
        })
            .then(function (response) {
                syncFormTokens();
                if (!response.body) {
                    throw new Error('The assistant could not be reached.');
                }
                return readStream(response.body.getReader(), handleEvent);
            })
            .catch(function (err) {
                syncFormTokens();
                addNote(err.message || 'Something went wrong sending that message.');
            })
            .then(function () {
                root.classList.remove('assistant--busy');
                setComposerEnabled(true);
                textarea.focus();
            });

        function handleEvent(event) {
            switch (event.type) {
                case 'assistant':
                    addMessage('Assistant', event.text, 'assistant');
                    break;
                case 'tool_result':
                    addToolResult(event);
                    break;
                case 'proposal':
                    addProposal(event);
                    break;
                case 'note':
                    addNote(event.text);
                    break;
                case 'error':
                    addNote(event.message);
                    break;
                default:
                    /* turn_start, tool_call and done need nothing drawn. */
                    break;
            }
        }
    }

    /* Parse an SSE byte stream into events. Only `data:` lines carry payload;
     * a keep-alive comment starts with ':' and is skipped. */
    function readStream(reader, onEvent) {
        var decoder = new TextDecoder();
        var buffer = '';

        function pump() {
            return reader.read().then(function (result) {
                if (result.done) {
                    return;
                }
                buffer += decoder.decode(result.value, { stream: true });
                var lines = buffer.split('\n');
                buffer = lines.pop();
                for (var i = 0; i < lines.length; i += 1) {
                    var line = lines[i];
                    if (line.indexOf('data:') !== 0) {
                        continue;
                    }
                    try {
                        onEvent(JSON.parse(line.slice(5).trim()));
                    } catch (e) {
                        /* A partial or unreadable event is not worth ending the
                         * stream over. */
                    }
                }
                return pump();
            });
        }

        return pump();
    }

    function setComposerEnabled(enabled) {
        if (!composer) {
            return;
        }
        textarea.disabled = !enabled;
        var buttons = composer.querySelectorAll('button');
        for (var i = 0; i < buttons.length; i += 1) {
            buttons[i].disabled = !enabled;
        }
    }

    if (composer) {
        composer.addEventListener('submit', function (event) {
            event.preventDefault();
            sendMessage(textarea.value);
        });
    }

    var existing = document.querySelectorAll('.assistant-proposal__actions button');
    for (var i = 0; i < existing.length; i += 1) {
        enhanceProposalButton(existing[i]);
    }

    var suggestions = document.querySelectorAll('.assistant__suggestion');
    for (var s = 0; s < suggestions.length; s += 1) {
        suggestions[s].addEventListener('click', function (event) {
            var text = event.currentTarget.getAttribute('data-suggestion');
            if (textarea) {
                textarea.value = text;
                textarea.focus();
            }
        });
    }
})();
