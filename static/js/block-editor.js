/**
 * Block editor field widget — integrates Editor.js with Trovato's
 * compound field system.
 *
 * Maps between Trovato's block format ({type, weight, data}) and
 * Editor.js's format ({id, type, data}). Serializes to a hidden
 * input on save.
 *
 * Loaded only for fields with widget: "block_editor".
 */
(function () {
    'use strict';

    var tr = function (source, args) {
        return window.trovatoText ? window.trovatoText(source, args) : String(source).replace(/\{([a-z_]+)\}/g, function (m, k) { return args && Object.prototype.hasOwnProperty.call(args, k) ? String(args[k]) : m; });
    };

    // -------------------------------------------------------------------------
    // Configuration
    // -------------------------------------------------------------------------

    var UPLOAD_ENDPOINT = '/api/v1/block-editor/upload';
    var PREVIEW_ENDPOINT = '/api/v1/block-editor/preview';

    // The upload limit is the server's, asked for once; the server checks the
    // upload again and its answer is the one that counts.
    var limitRequest = null;
    function requestUploadLimit() {
        if (!limitRequest) {
            limitRequest = Trovato.fetchJson('/file/upload-limit').catch(function () { return null; });
        }
        return limitRequest;
    }

    function humanSize(bytes) {
        var units = [[1073741824, 'GiB'], [1048576, 'MiB'], [1024, 'KiB']];
        for (var i = 0; i < units.length; i++) {
            if (bytes >= units[i][0] && bytes % units[i][0] === 0) {
                return (bytes / units[i][0]) + ' ' + units[i][1];
            }
        }
        return bytes + ' bytes';
    }

    /**
     * Upload an image the way the image tool would, after checking it against
     * the limit that applies to this person.
     */
    function uploadImage(file) {
        return requestUploadLimit().then(function (limit) {
            if (limit && limit.max_size) {
                var typed = limit.by_mime && limit.by_mime[file.type];
                var max = typed ? Math.min(typed, limit.max_size) : limit.max_size;
                if (file.size > max) {
                    Trovato.showMessage(tr('File too large (max {size})', { size: humanSize(max) }), 'error');
                    return { success: 0 };
                }
            }
            var formData = new FormData();
            formData.append('image', file);
            return Trovato.fetchJson(UPLOAD_ENDPOINT, { method: 'POST', body: formData })
                .catch(function (err) {
                    Trovato.showMessage(err && err.message ? err.message : tr('Upload failed'), 'error');
                    return { success: 0 };
                });
        });
    }

    // -------------------------------------------------------------------------
    // Trovato <-> Editor.js format mapping
    // -------------------------------------------------------------------------

    /**
     * Convert Trovato block array to Editor.js blocks.
     * Trovato: [{ type: "paragraph", weight: 0, data: { text: "..." } }]
     * Editor.js: { blocks: [{ id: "...", type: "paragraph", data: { text: "..." } }] }
     */
    function trovatoToEditorJs(blocks) {
        if (!blocks || !Array.isArray(blocks)) return { blocks: [] };

        // Sort by weight
        var sorted = blocks.slice().sort(function (a, b) {
            return (a.weight || 0) - (b.weight || 0);
        });

        return {
            blocks: sorted.map(function (block) {
                return {
                    id: block.id || generateId(),
                    type: block.type,
                    data: block.data || {}
                };
            })
        };
    }

    /**
     * Convert Editor.js output back to Trovato block array.
     */
    function editorJsToTrovato(editorData) {
        if (!editorData || !editorData.blocks) return [];

        return editorData.blocks.map(function (block, index) {
            return {
                type: block.type,
                weight: index,
                data: block.data || {}
            };
        });
    }

    /**
     * Generate a simple random ID for blocks.
     */
    function generateId() {
        return Math.random().toString(36).substring(2, 10);
    }

    // -------------------------------------------------------------------------
    // Editor initialization
    // -------------------------------------------------------------------------

    /**
     * Initialize a block editor instance on a container element.
     *
     * @param {HTMLElement} container - The element to host the editor
     * @param {HTMLInputElement} hiddenInput - Hidden input for serialized data
     * @param {string[]} allowedTypes - Allowed block types
     * @param {boolean} readOnly - Whether the editor is read-only
     */
    function initBlockEditor(container, hiddenInput, allowedTypes, readOnly) {
        // Parse existing data
        var existingBlocks = [];
        try {
            if (hiddenInput.value) {
                existingBlocks = JSON.parse(hiddenInput.value);
            }
        } catch (e) {
            // Start fresh on parse error
        }

        var editorData = trovatoToEditorJs(existingBlocks);

        // Check if Editor.js is available
        if (typeof EditorJS === 'undefined') {
            var notice = document.createElement('p');
            notice.style.color = 'var(--gray-500, #999)';
            notice.textContent = tr('Editor.js not loaded. Falling back to JSON editor.');
            container.innerHTML = '';
            container.appendChild(notice);
            renderFallbackEditor(container, hiddenInput, existingBlocks);
            return;
        }

        // Build tool config based on allowed types
        var tools = buildToolConfig(allowedTypes || []);

        // Say what an image may weigh before one is chosen: the largest limit
        // among the image types, from the server.
        requestUploadLimit().then(function (limit) {
            if (!limit || !limit.max_size) return;
            var images = ['image/jpeg', 'image/png', 'image/gif', 'image/webp'];
            var max = Math.max.apply(null, images.map(function (m) {
                var typed = limit.by_mime && limit.by_mime[m];
                return typed ? Math.min(typed, limit.max_size) : limit.max_size;
            }));
            var note = document.createElement('p');
            note.className = 'block-editor__limit';
            note.textContent = tr('Images: max {size}', { size: humanSize(max) });
            if (container.parentNode) {
                container.parentNode.insertBefore(note, container.nextSibling);
            }
        });

        var editor = new EditorJS({
            holder: container,
            data: editorData,
            readOnly: readOnly || false,
            tools: tools,
            placeholder: tr('Start writing or click + to add a block...'),
            onChange: function () {
                editor._told = true;
                // Debounce save
                if (editor._saveTimer) clearTimeout(editor._saveTimer);
                editor._saveTimer = setTimeout(function () {
                    saveEditorData(editor, hiddenInput);
                }, 300);
            }
        });

        // Store reference for form submission
        container._editorInstance = editor;
        if (isListOfBlocks(hiddenInput.value)) {
            rememberFirst(editor);
        }
    }

    /**
     * Whether `value` is a stored list of blocks. Anything else is replaced by
     * what the editor says, an empty value among them.
     */
    function isListOfBlocks(value) {
        try {
            return Array.isArray(JSON.parse(value));
        } catch (e) {
            return false;
        }
    }

    /**
     * Remember what `editor` says of the blocks it was given. It says them in a
     * way of its own (without the ones it finds empty, with what a tool adds),
     * so written back unchanged they would look changed to the server.
     */
    function rememberFirst(editor) {
        Promise.resolve(editor.isReady).then(function () {
            return editor.save();
        }).then(function (outputData) {
            editor._first = JSON.stringify(editorJsToTrovato(outputData));
        }).catch(function () {
            // Without it every submission writes, as for a field that held nothing.
        });
    }

    /**
     * Write what the editor says into its hidden input, unless that is what it
     * said of the blocks it was given: then the value stays as it is. Once the
     * editor has told of a change it is always written: the change may have been
     * made before the first answer, or be undone by now.
     */
    function writeBlocks(editor, hiddenInput, outputData) {
        var now = JSON.stringify(editorJsToTrovato(outputData));
        if (now !== editor._first || editor._told) {
            hiddenInput.value = now;
        }
    }

    /**
     * Build Editor.js tool configuration from allowed block types.
     */
    function buildToolConfig(allowedTypes) {
        var tools = {};
        var all = !allowedTypes.length; // Empty = allow all

        if (all || allowedTypes.indexOf('heading') >= 0) {
            if (typeof Header !== 'undefined') {
                tools.header = {
                    class: Header,
                    config: { levels: [2, 3, 4], defaultLevel: 2 }
                };
            }
        }

        if (all || allowedTypes.indexOf('list') >= 0) {
            if (typeof List !== 'undefined') {
                tools.list = { class: List, inlineToolbar: true };
            }
        }

        if (all || allowedTypes.indexOf('quote') >= 0) {
            if (typeof Quote !== 'undefined') {
                tools.quote = { class: Quote, inlineToolbar: true };
            }
        }

        if (all || allowedTypes.indexOf('code') >= 0) {
            if (typeof CodeTool !== 'undefined') {
                tools.code = { class: CodeTool };
            }
        }

        if (all || allowedTypes.indexOf('image') >= 0) {
            if (typeof ImageTool !== 'undefined') {
                tools.image = {
                    class: ImageTool,
                    config: {
                        uploader: { uploadByFile: uploadImage },
                        field: 'image'
                    }
                };
            }
        }

        if (all || allowedTypes.indexOf('delimiter') >= 0) {
            if (typeof Delimiter !== 'undefined') {
                tools.delimiter = { class: Delimiter };
            }
        }

        if (all || allowedTypes.indexOf('embed') >= 0) {
            if (typeof Embed !== 'undefined') {
                tools.embed = {
                    class: Embed,
                    config: {
                        services: {
                            youtube: true,
                            vimeo: true
                        }
                    }
                };
            }
        }

        return tools;
    }

    /**
     * Save editor data to hidden input.
     */
    function saveEditorData(editor, hiddenInput) {
        editor.save().then(function (outputData) {
            writeBlocks(editor, hiddenInput, outputData);
        }).catch(function (err) {
            console.error('Block editor save failed:', err);
        });
    }

    // -------------------------------------------------------------------------
    // Fallback editor (when Editor.js is not loaded)
    // -------------------------------------------------------------------------

    function renderFallbackEditor(container, hiddenInput, blocks) {
        var textarea = document.createElement('textarea');
        textarea.className = 'form-textarea';
        textarea.rows = 12;
        textarea.style.fontFamily = 'monospace';
        textarea.style.fontSize = '0.875rem';
        textarea.value = JSON.stringify(blocks, null, 2);

        textarea.addEventListener('input', function () {
            try {
                JSON.parse(textarea.value);
                textarea.style.borderColor = '';
                hiddenInput.value = textarea.value;
            } catch (e) {
                textarea.style.borderColor = 'red';
            }
        });

        container.appendChild(textarea);
    }

    // -------------------------------------------------------------------------
    // Preview (Story 24.8)
    // -------------------------------------------------------------------------

    /**
     * Load a server-side preview of the current block content.
     */
    function loadPreview(editor, previewContainer) {
        if (!editor) return;

        var loading = document.createElement('p');
        loading.textContent = tr('Loading preview...');
        previewContainer.innerHTML = '';
        previewContainer.appendChild(loading);

        editor.save().then(function (outputData) {
            var blocks = editorJsToTrovato(outputData);

            Trovato.fetchJson(PREVIEW_ENDPOINT, { method: 'POST', json: { blocks: blocks } })
                .then(function (response) {
                    // Server-side rendering uses ammonia sanitization, but
                    // use a sandboxed iframe for defense-in-depth.
                    var html = (response && response.html) || '<p>' + tr('No content.') + '</p>';
                    var iframe = document.createElement('iframe');
                    iframe.sandbox = 'allow-same-origin';
                    iframe.style.width = '100%';
                    iframe.style.border = 'none';
                    previewContainer.innerHTML = '';
                    previewContainer.appendChild(iframe);
                    var doc = iframe.contentDocument || iframe.contentWindow.document;
                    doc.open();
                    doc.write('<!DOCTYPE html><html><body>' + html + '</body></html>');
                    doc.close();
                    // Auto-resize iframe to content height
                    iframe.style.height = doc.body.scrollHeight + 'px';
                })
                .catch(function (err) {
                    previewContainer.textContent = tr('Preview failed: {message}', { message: err.message });
                });
        });
    }

    // -------------------------------------------------------------------------
    // Auto-initialization
    // -------------------------------------------------------------------------

    function initAll() {
        // Find all block editor containers
        var containers = document.querySelectorAll('[data-block-editor]');
        containers.forEach(function (container) {
            var inputName = container.dataset.blockEditorInput;
            var hiddenInput = inputName
                ? document.querySelector('input[name="' + inputName + '"]')
                : container.previousElementSibling;

            if (!hiddenInput) return;

            var allowedTypes = (container.dataset.blockTypes || '').split(',').filter(Boolean);
            var readOnly = container.dataset.readOnly === 'true';

            initBlockEditor(container, hiddenInput, allowedTypes, readOnly);

            // Preview button
            var previewBtn = container.parentElement
                ? container.parentElement.querySelector('[data-block-preview]')
                : null;
            if (previewBtn) {
                var previewContainer = document.createElement('div');
                previewContainer.className = 'block-editor-preview';
                previewBtn.parentElement.appendChild(previewContainer);

                previewBtn.addEventListener('click', function () {
                    loadPreview(container._editorInstance, previewContainer);
                });
            }
        });
    }

    // Bind form submit to save all editors before submitting
    function bindFormSave() {
        var forms = document.querySelectorAll('form');
        forms.forEach(function (form) {
            form.addEventListener('submit', function (e) {
                // The second pass, after the editors have written their
                // hidden inputs: let it through.
                if (form._blockEditorSaved) {
                    form._blockEditorSaved = false;
                    return;
                }

                var containers = form.querySelectorAll('[data-block-editor]');
                var editors = [];
                containers.forEach(function (container) {
                    var editor = container._editorInstance;
                    if (editor && editor.save) {
                        var inputName = container.dataset.blockEditorInput;
                        var hiddenInput = inputName
                            ? form.querySelector('input[name="' + inputName + '"]')
                            : container.previousElementSibling;

                        if (hiddenInput) {
                            editors.push({ editor: editor, input: hiddenInput });
                        }
                    }
                });

                if (editors.length > 0) {
                    // Hold the submission until every editor has saved, then
                    // submit again with the button that was pressed. A form
                    // has several (Save, Preview, Delete), and form.submit()
                    // would send none of them, so the server would take every
                    // Preview for a Save.
                    var submitter = e.submitter || null;
                    // In a task of its own: the editors' saves can settle in a
                    // microtask that runs while this submission is still being
                    // dispatched, and a requestSubmit() made then is dropped
                    // without a word (the form is still "firing submission
                    // events"), so the first Save did nothing.
                    var resubmit = function () {
                        setTimeout(function () {
                            form._blockEditorSaved = true;
                            if (typeof form.requestSubmit === 'function') {
                                form.requestSubmit(submitter);
                            } else {
                                form.submit();
                            }
                        }, 0);
                    };
                    e.preventDefault();
                    Promise.all(editors.map(function (entry) {
                        return entry.editor.save().then(function (outputData) {
                            writeBlocks(entry.editor, entry.input, outputData);
                        });
                    })).then(resubmit).catch(function (err) {
                        console.error('Block editor save failed on submit:', err);
                        // Submit anyway with last known data
                        resubmit();
                    });
                }
            });
        });
    }

    // Bootstrap
    if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', function () {
            initAll();
            bindFormSave();
        });
    } else {
        initAll();
        bindFormSave();
    }

    // Expose for external use
    window.BlockEditor = {
        init: initBlockEditor,
        trovatoToEditorJs: trovatoToEditorJs,
        editorJsToTrovato: editorJsToTrovato,
        loadPreview: loadPreview
    };
})();
