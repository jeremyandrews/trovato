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

    function initFileUploadWidgets() {
        var widgets = document.querySelectorAll('.file-upload-widget');
        widgets.forEach(initWidget);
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
            previewDiv.style.display = 'none';
            inputDiv.style.display = '';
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

            // The page's token, not the form's: spending the form's `_token`
            // would leave the form unable to save.
            Trovato.fetchJson('/file/upload', { method: 'POST', body: formData })
                .then(function(response) {
                    if (response && response.success && response.file) {
                        onUploadSuccess(response.file);
                    } else {
                        onUploadError((response && response.message) || tr('Upload failed'));
                    }
                })
                .catch(function(err) {
                    onUploadError(err.message);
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

            previewDiv.style.display = '';
            inputDiv.style.display = 'none';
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
