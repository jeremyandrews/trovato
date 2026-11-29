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

    var MAX_FILE_SIZE = 10 * 1024 * 1024;

    function initFileUploadWidgets() {
        var widgets = document.querySelectorAll('.file-upload-widget');
        widgets.forEach(initWidget);
    }

    function initWidget(widget) {
        var fieldName = widget.dataset.field;
        var hiddenInput = widget.querySelector('input[type="hidden"]');
        var previewDiv = widget.querySelector('.file-upload-widget__preview');
        var inputDiv = widget.querySelector('.file-upload-widget__input');
        var fileInput = widget.querySelector('.file-upload-widget__file');
        var statusSpan = widget.querySelector('.file-upload-widget__status');
        var removeBtn = widget.querySelector('.file-upload-widget__remove');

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
            if (file.size > MAX_FILE_SIZE) {
                statusSpan.textContent = tr('File too large (max 10 MB)');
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
