/**
 * File upload widget for admin content forms.
 *
 * Handles AJAX upload to /file/upload with CSRF token,
 * stores returned file UUID in hidden input for form submission.
 */
(function() {
    'use strict';

    var tr = function (source, args) {
        return window.trovatoText ? window.trovatoText(source, args) : String(source).replace(/\{([a-z_]+)\}/g, function (m, k) { return args && Object.prototype.hasOwnProperty.call(args, k) ? String(args[k]) : m; });
    };

    // The limit is the server's: the widget carries it (`data-max-size`), or
    // asks for it once (`/file/upload-limit`). The check below is a convenience;
    // the server checks again, and its answer is the one that counts.
    var limitRequest = null;
    function requestLimit() {
        if (!limitRequest) {
            limitRequest = Trovato.fetchJson('/file/upload-limit').catch(function() { return null; });
        }
        return limitRequest;
    }

    // 25 MiB, 2000 bytes: whole units, as the server writes sizes.
    function humanSize(bytes) {
        var units = [[1073741824, 'GiB'], [1048576, 'MiB'], [1024, 'KiB']];
        for (var i = 0; i < units.length; i++) {
            if (bytes >= units[i][0] && bytes % units[i][0] === 0) {
                return (bytes / units[i][0]) + ' ' + units[i][1];
            }
        }
        return bytes + ' bytes';
    }

    // The uploads under way, the first one running. One at a time: each spends
    // the page's single use CSRF token, and the next is in its answer.
    var uploads = [];
    // The submissions that wait for their form's uploads, one for each form.
    var held = [];

    function startUpload(form, run) {
        uploads.push({ form: form, run: run });
        if (uploads.length === 1) run();
    }

    // The running upload ended. A submission that waited goes on once its
    // form's last upload is in, and not at all when one failed: it would save
    // the item without the file.
    function endUpload(failure) {
        var form = uploads.shift().form;
        var waiting = held.filter(function (h) { return h.form === form; })[0];
        if (waiting && (failure || !isUploading(form))) {
            held.splice(held.indexOf(waiting), 1);
            if (failure) {
                Trovato.showError(new Error(failure));
            } else {
                // In a task of its own: a submission asked for while another is
                // being dispatched is dropped.
                setTimeout(function () { form.requestSubmit(waiting.submitter); }, 0);
            }
        }
        if (uploads.length) uploads[0].run();
    }

    function isUploading(form) {
        return uploads.some(function (u) { return u.form === form; });
    }

    // Before the form's own listeners, which run when it is sent for good.
    document.addEventListener('submit', function (e) {
        var form = e.target;
        if (!isUploading(form)) return;
        e.preventDefault();
        e.stopPropagation();
        held = held.filter(function (h) { return h.form !== form; });
        held.push({ form: form, submitter: e.submitter || null });
    }, true);

    // The widgets already set up: "Add another" puts new ones on the page.
    var ready = new WeakSet();
    function initWidgets() {
        document.querySelectorAll('.file-upload-widget').forEach(function (widget) {
            if (ready.has(widget)) return;
            ready.add(widget);
            initWidget(widget);
        });
    }
    document.addEventListener('trovato:content', initWidgets);

    function initFileUploadWidgets() {
        initWidgets();
        // The standalone dropzone template: its hint names the limit the server
        // reports for this person when the page did not supply one.
        document.querySelectorAll('[data-fill-upload-limit]').forEach(function (note) {
            requestLimit().then(function (found) {
                if (found && found.max_size_text) {
                    note.textContent = '\u00b7 ' + tr('Max {size}', { size: found.max_size_text });
                }
            });
        });
    }

    function initWidget(widget) {
        var fieldName = widget.dataset.field;
        var hiddenInput = widget.querySelector('input[type="hidden"]');
        var previewDiv = widget.querySelector('.file-upload-widget__preview');
        var inputDiv = widget.querySelector('.file-upload-widget__input');
        var fileInput = widget.querySelector('.file-upload-widget__file');
        var statusSpan = widget.querySelector('.file-upload-widget__status');
        var removeBtn = widget.querySelector('.file-upload-widget__remove');

        // What this person may upload: from the widget, else from the server.
        var limit = null;
        if (widget.dataset.maxSize) {
            var byMime = {};
            try { byMime = JSON.parse(widget.dataset.maxSizeByMime || '{}'); } catch (e) { byMime = {}; }
            limit = { max_size: Number(widget.dataset.maxSize), by_mime: byMime };
        } else {
            requestLimit().then(function(found) {
                if (!found || !found.max_size) return;
                limit = found;
                var note = widget.querySelector('.file-upload-widget__max');
                if (!note) {
                    var help = widget.querySelector('.form-item__description');
                    if (!help) return;
                    note = document.createElement('span');
                    note.className = 'file-upload-widget__max';
                    help.insertBefore(document.createTextNode(' '), help.firstChild);
                    help.insertBefore(note, help.firstChild);
                }
                note.textContent = tr('Max {size}.', { size: found.max_size_text });
            });
        }

        function maxFor(file) {
            if (!limit) return null;
            var typed = limit.by_mime && limit.by_mime[file.type];
            return typed ? Math.min(typed, limit.max_size) : limit.max_size;
        }

        fileInput.addEventListener('change', function(e) {
            if (e.target.files.length === 0) return;
            uploadFile(e.target.files[0]);
            e.target.value = '';
        });

        removeBtn.addEventListener('click', function() {
            hiddenInput.value = '';
            previewDiv.hidden = true;
            inputDiv.hidden = false;
            var nameSpan = previewDiv.querySelector('.file-upload-widget__filename');
            if (nameSpan) nameSpan.textContent = '';
            var img = previewDiv.querySelector('.file-upload-widget__image');
            if (img) img.remove();
        });

        function uploadFile(file) {
            var max = maxFor(file);
            if (max !== null && file.size > max) {
                statusSpan.textContent = tr('File too large (max {size})', { size: humanSize(max) });
                statusSpan.className = 'file-upload-widget__status file-upload-widget__status--error';
                return;
            }

            statusSpan.textContent = tr('Uploading...');
            statusSpan.className = 'file-upload-widget__status';

            var formData = new FormData();
            formData.append('file', file);

            startUpload(hiddenInput.form, function() {
                // The page's token, not the form's: spending the form's `_token`
                // would leave the form unable to save.
                Trovato.fetchJson('/file/upload', { method: 'POST', body: formData })
                    .then(function(response) {
                        if (!response || !response.success || !response.file) {
                            throw new Error((response && response.message) || tr('Upload failed'));
                        }
                        onUploadSuccess(response.file);
                        return null;
                    })
                    .catch(function(err) {
                        onUploadError(err.message);
                        return err.message;
                    })
                    .then(endUpload);
            });
        }

        function onUploadSuccess(file) {
            hiddenInput.value = file.id;
            statusSpan.textContent = '';

            var nameSpan = previewDiv.querySelector('.file-upload-widget__filename');
            if (nameSpan) {
                nameSpan.textContent = file.filename + ' (' + formatBytes(file.size) + ')';
            }

            // Show image preview for image types
            var existingImg = previewDiv.querySelector('.file-upload-widget__image');
            if (existingImg) existingImg.remove();
            if (file.mime_type && file.mime_type.indexOf('image/') === 0) {
                var img = document.createElement('img');
                img.src = file.url;
                img.alt = file.filename;
                img.className = 'file-upload-widget__image';
                previewDiv.insertBefore(img, previewDiv.firstChild);
            }

            previewDiv.hidden = false;
            inputDiv.hidden = true;
        }

        function onUploadError(message) {
            statusSpan.textContent = message;
            statusSpan.className = 'file-upload-widget__status file-upload-widget__status--error';
        }
    }

    function formatBytes(bytes) {
        if (bytes === 0) return '0 B';
        var k = 1024;
        var sizes = ['B', 'KB', 'MB', 'GB'];
        var i = Math.floor(Math.log(bytes) / Math.log(k));
        return parseFloat((bytes / Math.pow(k, i)).toFixed(1)) + ' ' + sizes[i];
    }

    if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', initFileUploadWidgets);
    } else {
        initFileUploadWidgets();
    }
})();
