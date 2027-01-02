// Trovato AJAX framework
window.Trovato = window.Trovato || {};

// The words scripts show, in the page's language: trovatoText('Close') reads
// the translated table every page renders (templates/script-text.html, a
// <template data-trovato-text>), and is the English source where the table
// has no entry. {name} placeholders are filled from args. A script never sets
// a literal word into the page (interface_text_guard_test).
(function () {
    var table = null;
    window.trovatoText = function (source, args) {
        if (table === null) {
            table = {};
            document.querySelectorAll('template[data-trovato-text]').forEach(function (tpl) {
                if (!tpl.content) return;
                tpl.content.querySelectorAll('[data-s]').forEach(function (el) {
                    table[el.getAttribute('data-s')] = el.textContent;
                });
            });
        }
        var text = Object.prototype.hasOwnProperty.call(table, source) ? table[source] : String(source);
        return text.replace(/\{([a-z_]+)\}/g, function (m, name) {
            return args && Object.prototype.hasOwnProperty.call(args, name) ? String(args[name]) : m;
        });
    };
})();

// Announce a message to screen readers via the live region.
// Clears after 5 seconds to allow re-announcement of the same message.
Trovato.announce = function(message) {
    var el = document.getElementById('trovato-announcements');
    if (el) {
        el.textContent = message;
        setTimeout(function() { el.textContent = ''; }, 5000);
    }
};

// ---------------------------------------------------------------------------
// Trovato.fetch: the one way a script talks to the site (B85b).
//
// Every request a script makes goes through here, so each one gets the same
// three things right:
//
// - The CSRF token. A state-changing request (anything but GET and HEAD)
//   carries the page's token, read from the `csrf-token` meta tag, in the
//   X-CSRF-Token header. Tokens are single use: the kernel answers every
//   request whose header token it accepted with the next one in the same
//   header, and this replaces the page's token with it, so a second request
//   from the same page is not refused. (`options.csrfToken` sends a token of
//   the caller's own instead; the next one then goes to
//   `options.onCsrfToken`, not to the page.)
// - JSON. `options.json` is sent as a JSON body with its content type.
// - Errors. A response that is not 2xx rejects with an Error whose `message`
//   is the server's own (`message` of the kernel's JSON error body, or of a
//   plugin's `{"error": …}`), with `status` and `body` attached.
//
// Resolves to the Response. Trovato.fetchJson resolves to its parsed body.
// ---------------------------------------------------------------------------

// The page's CSRF token, from the `csrf-token` meta tag every signed-in page
// carries. Never a form's `_token`: spending that would leave the form unable
// to submit.
Trovato.csrfToken = function() {
    var meta = document.querySelector('meta[name="csrf-token"]');
    return meta ? meta.getAttribute('content') || '' : '';
};

// Replace the page's CSRF token (the meta tag, created if missing).
Trovato.setCsrfToken = function(token) {
    if (!token) return;
    var meta = document.querySelector('meta[name="csrf-token"]');
    if (!meta) {
        meta = document.createElement('meta');
        meta.setAttribute('name', 'csrf-token');
        document.head.appendChild(meta);
    }
    meta.setAttribute('content', token);
};

// The message to show for a failed response's parsed body.
Trovato.errorMessage = function(body, status) {
    if (body && typeof body === 'object') {
        if (typeof body.message === 'string' && body.message) return body.message;
        if (typeof body.error === 'string' && body.error) return body.error;
        if (body.error && typeof body.error.message === 'string') return body.error.message;
    }
    if (typeof body === 'string' && body && body.length < 300 && body.indexOf('<') === -1) {
        return body;
    }
    return 'The request failed' + (status ? ' (' + status + ')' : '') + '. Please try again.';
};

Trovato.fetch = function(url, options) {
    options = options || {};
    var init = {};
    for (var key in options) {
        if (Object.prototype.hasOwnProperty.call(options, key) &&
            ['json', 'csrfToken', 'onCsrfToken'].indexOf(key) === -1) {
            init[key] = options[key];
        }
    }
    init.credentials = init.credentials || 'same-origin';
    var method = (init.method || 'GET').toUpperCase();
    var headers = new Headers(init.headers || {});
    if (options.json !== undefined) {
        headers.set('Content-Type', 'application/json');
        init.body = JSON.stringify(options.json);
        if (method === 'GET') method = init.method = 'POST';
    }
    if (method !== 'GET' && method !== 'HEAD' && !headers.has('X-CSRF-Token')) {
        var token = options.csrfToken !== undefined ? options.csrfToken : Trovato.csrfToken();
        if (token) headers.set('X-CSRF-Token', token);
    }
    init.headers = headers;

    return window.fetch(url, init).then(function(response) {
        var fresh = response.headers.get('X-CSRF-Token');
        if (fresh) {
            if (options.csrfToken !== undefined) {
                if (typeof options.onCsrfToken === 'function') options.onCsrfToken(fresh);
            } else {
                Trovato.setCsrfToken(fresh);
            }
        }
        if (response.ok) return response;
        var type = response.headers.get('Content-Type') || '';
        var read = type.indexOf('json') !== -1
            ? response.json().catch(function() { return null; })
            : response.text().catch(function() { return ''; });
        return read.then(function(body) {
            var error = new Error(Trovato.errorMessage(body, response.status));
            error.status = response.status;
            error.body = body;
            error.response = response;
            throw error;
        });
    }, function() {
        throw new Error('Could not reach the site. Check your connection and try again.');
    });
};

// Trovato.fetch, resolving to the parsed JSON body (null for an empty one).
Trovato.fetchJson = function(url, options) {
    return Trovato.fetch(url, options).then(function(response) {
        return response.text().then(function(text) {
            return text ? JSON.parse(text) : null;
        });
    });
};

// Show a message in the page's messages area, the way the server shows a
// status message: `level` is "status", "warning" or "error". `container`, when
// given, is where it goes instead (its content is replaced). Announced to
// screen readers either way.
Trovato.showMessage = function(text, level, container) {
    level = level || 'status';
    var box = document.createElement('div');
    box.className = 'message message--' + level;
    box.setAttribute('role', level === 'error' ? 'alert' : 'status');
    box.textContent = text;
    if (container) {
        container.textContent = '';
        container.appendChild(box);
        container.hidden = false;
        if (container.style && container.style.display === 'none') container.style.display = '';
    } else {
        var area = document.querySelector('.messages, .admin-messages');
        if (!area) {
            area = document.createElement('div');
            area.className = 'messages';
            var main = document.querySelector('main .container, main, body');
            main.insertBefore(area, main.firstChild);
        }
        area.appendChild(box);
    }
    if (level !== 'error') Trovato.announce(text);
    return box;
};

// Show a failed request's message (an Error from Trovato.fetch).
Trovato.showError = function(error, container) {
    return Trovato.showMessage(error && error.message ? error.message : String(error), 'error', container);
};

Trovato.ajax = {
    // Execute an array of AJAX commands
    executeCommands: function(commands) {
        commands.forEach(function(cmd) {
            Trovato.ajax.executeCommand(cmd);
        });
    },

    // Say that a command put new HTML on the page, so a script that sets up
    // each of its widgets sets up the new ones too (file-upload.js).
    contentAdded: function() {
        document.dispatchEvent(new CustomEvent('trovato:content'));
    },

    // Execute a single AJAX command
    executeCommand: function(cmd) {
        var el;
        switch (cmd.command) {
            case 'replace':
                el = document.querySelector(cmd.selector);
                if (el) el.innerHTML = cmd.html;
                Trovato.ajax.contentAdded();
                Trovato.announce(cmd.announcement || 'Content updated');
                break;

            case 'append':
                el = document.querySelector(cmd.selector);
                if (el) el.insertAdjacentHTML('beforeend', cmd.html);
                Trovato.ajax.contentAdded();
                Trovato.announce(cmd.announcement || 'Item added');
                break;

            case 'prepend':
                el = document.querySelector(cmd.selector);
                if (el) el.insertAdjacentHTML('afterbegin', cmd.html);
                Trovato.ajax.contentAdded();
                Trovato.announce(cmd.announcement || 'Item added');
                break;

            case 'remove':
                el = document.querySelector(cmd.selector);
                if (el) el.remove();
                Trovato.announce(cmd.announcement || 'Item removed');
                break;

            case 'alert':
                Trovato.showMessage(cmd.message, 'warning');
                break;

            case 'redirect':
                window.location.href = cmd.url;
                break;

            case 'add_class':
                el = document.querySelector(cmd.selector);
                if (el) el.classList.add(cmd.class);
                break;

            case 'remove_class':
                el = document.querySelector(cmd.selector);
                if (el) el.classList.remove(cmd.class);
                break;

            case 'set_attribute':
                el = document.querySelector(cmd.selector);
                if (el) el.setAttribute(cmd.name, cmd.value);
                break;

            case 'focus':
                el = document.querySelector(cmd.selector);
                if (el) el.focus();
                break;

            case 'scroll_to':
                el = document.querySelector(cmd.selector);
                if (el) el.scrollIntoView({ behavior: 'smooth' });
                break;

            case 'invoke_callback':
                // Resolve nested callback path (e.g., "Trovato.updateFieldDelta")
                var parts = cmd.callback.split('.');
                var fn = window;
                for (var i = 0; i < parts.length; i++) {
                    fn = fn[parts[i]];
                    if (!fn) break;
                }
                if (typeof fn === 'function') {
                    fn(cmd.args);
                }
                break;

            default:
                console.warn('Unknown AJAX command:', cmd.command);
        }
    },

    // Serialize form to JSON object.
    // Handles both flat keys ("title") and array notation ("tags[0]", "field[1][value]").
    serializeForm: function(form) {
        var values = {};
        var formData = new FormData(form);
        formData.forEach(function(value, key) {
            if (key.indexOf('[') === -1) {
                // Simple key — flat assignment
                values[key] = value;
                return;
            }

            // Array/nested notation: split "field[0][value]" into ["field", "0", "value"]
            var base = key.substring(0, key.indexOf('['));
            var segments = [];
            var rest = key.substring(key.indexOf('['));
            var match;
            var re = /\[([^\]]*)\]/g;
            while ((match = re.exec(rest)) !== null) {
                segments.push(match[1]);
            }

            // Build the nested structure
            var target = values;
            if (!(base in target)) {
                // First segment determines array vs object
                target[base] = (/^\d+$/.test(segments[0])) ? [] : {};
            }
            target = target[base];

            for (var i = 0; i < segments.length - 1; i++) {
                var seg = segments[i];
                var nextSeg = segments[i + 1];
                if (!(seg in target) && !Array.isArray(target[seg])) {
                    target[seg] = (/^\d+$/.test(nextSeg)) ? [] : {};
                }
                target = target[seg];
            }

            var lastSeg = segments[segments.length - 1];
            if (lastSeg === '') {
                // "field[]" push notation
                if (!Array.isArray(values[base])) {
                    values[base] = [];
                }
                values[base].push(value);
            } else {
                target[lastSeg] = value;
            }
        });
        return values;
    },

    // Submit an AJAX request.
    //
    // CSRF tokens are single use, so the form carries one for AJAX apart from
    // the one it is submitted with (`_ajax_token`), and every response carries
    // the next in its X-CSRF-Token header. A form rendered without one falls
    // back to `_token`, which the AJAX call then replaces the same way.
    submit: function(form, trigger) {
        var formBuildId = form.querySelector('input[name="_form_build_id"]');
        if (!formBuildId) {
            console.error('Form missing _form_build_id');
            return;
        }
        var tokenInput = form.querySelector('input[name="_ajax_token"]') ||
            form.querySelector('input[name="_token"]');

        var payload = {
            form_build_id: formBuildId.value,
            trigger: trigger,
            values: Trovato.ajax.serializeForm(form)
        };

        Trovato.fetchJson('/system/ajax', {
            method: 'POST',
            json: payload,
            csrfToken: tokenInput ? tokenInput.value : '',
            onCsrfToken: function(next) {
                if (tokenInput) tokenInput.value = next;
            }
        })
        .then(function(data) {
            if (data && data.commands && data.commands.length > 0) {
                Trovato.ajax.executeCommands(data.commands);
            }
        })
        .catch(function(error) {
            Trovato.showError(error);
        });
    }
};

// Event delegation for AJAX triggers
document.addEventListener('click', function(e) {
    var trigger = e.target.closest('[data-ajax-trigger]');
    if (!trigger) return;

    e.preventDefault();

    var form = trigger.closest('form');
    if (!form) {
        console.error('AJAX trigger not inside a form');
        return;
    }

    var triggerName = trigger.getAttribute('data-ajax-trigger');
    Trovato.ajax.submit(form, triggerName);
});

// Update multi-value field metadata after add/remove operations.
// Called via invoke_callback from the kernel's AJAX response.
// Args: { field: "field_name", count: N }
Trovato.updateFieldDelta = function(args) {
    if (!args || !args.field) return;

    // Update the hidden count input if it exists
    var countInput = document.querySelector(
        'input[name="' + args.field + '_count"]'
    );
    if (countInput) {
        countInput.value = args.count;
    }

    // Update data-count attribute on the wrapper
    var wrapper = document.getElementById(args.field + '-wrapper');
    if (wrapper) {
        wrapper.setAttribute('data-count', args.count);
    }

    // Hide "Add another" once the field holds as many values as it may.
    var maxItems = wrapper && wrapper.getAttribute('data-max-items');
    if (maxItems) {
        var addBtn = wrapper.querySelector(
            '[data-ajax-trigger="add_' + args.field + '"]'
        );
        if (addBtn) {
            addBtn.hidden = args.count >= parseInt(maxItems, 10);
        }
    }
};

// Announce flash/status messages to screen readers on page load.
// Messages rendered server-side (non-AJAX) need explicit announcement
// since they aren't created via AJAX commands.
// This file loads in <head>, so it waits for the page.
document.addEventListener('DOMContentLoaded', function announceFlashMessages() {
    var messages = document.querySelectorAll('.message, .messages .status, [role="alert"]');
    if (messages.length === 0) return;
    // Small delay so the live region is registered by assistive tech first
    setTimeout(function() {
        var texts = [];
        messages.forEach(function(msg) {
            var text = msg.textContent.trim();
            if (text) texts.push(text);
        });
        if (texts.length > 0) {
            Trovato.announce(texts.join('. '));
        }
    }, 100);
});

// Reset the add field form after successful submission
Trovato.resetAddFieldForm = function() {
    // The section around the form carries the id; the form is the one its
    // "Add field" button submits.
    var section = document.getElementById('add-field-form');
    var form = section && section.querySelector('form');
    if (form) {
        form.reset();
        // Clear the userEdited flag so auto-generation works again
        var nameInput = form.querySelector('input[name="name"]');
        if (nameInput) {
            delete nameInput.dataset.userEdited;
        }
    }
};
