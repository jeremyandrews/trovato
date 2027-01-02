/**
 * Media Picker — modal component for browsing and selecting media files.
 *
 * Usage:
 *   MediaPicker.open({
 *     onSelect: function(media) { console.log(media.id, media.url); },
 *     type: 'image',  // optional: filter by type
 *   });
 *
 * Requires authentication (uses session cookies automatically).
 */
(function() {
  'use strict';

  var tr = function (source, args) {
    return window.trovatoText ? window.trovatoText(source, args) : String(source).replace(/\{([a-z_]+)\}/g, function (m, k) { return args && Object.prototype.hasOwnProperty.call(args, k) ? String(args[k]) : m; });
  };

  var modal = null;
  var callback = null;
  // The `next` of the last page loaded: where "Load more" goes on from.
  var currentAfter = null;
  // Each load's number: only the newest one's answer is shown, so an answer
  // for an earlier search never lands in the grid or moves `currentAfter`.
  var loads = 0;
  // Whether a "Load more" is on its way: a second click waits for it.
  var loadingMore = false;
  var currentType = '';
  var currentSearch = '';

  function createModal() {
    if (modal) return;

    var overlay = document.createElement('div');
    overlay.className = 'media-picker-overlay';
    overlay.innerHTML = [
      '<div class="media-picker-modal">',
      '  <div class="media-picker-header">',
      '    <h3>' + escapeHtml(tr('Select Media')) + '</h3>',
      '    <button class="media-picker-close" aria-label="' + escapeAttr(tr('Close')) + '">&times;</button>',
      '  </div>',
      '  <div class="media-picker-tabs">',
      '    <button class="media-picker-tab media-picker-tab--active" data-tab="browse">' + escapeHtml(tr('Browse Existing')) + '</button>',
      '    <button class="media-picker-tab" data-tab="upload">' + escapeHtml(tr('Upload New')) + '</button>',
      '  </div>',
      '  <div class="media-picker-toolbar">',
      '    <select class="media-picker-type-filter">',
      '      <option value="">' + escapeHtml(tr('All types')) + '</option>',
      '      <option value="image">' + escapeHtml(tr('Images')) + '</option>',
      '      <option value="document">' + escapeHtml(tr('Documents')) + '</option>',
      '    </select>',
      '    <input type="text" class="media-picker-search" placeholder="' + escapeAttr(tr('Search files...')) + '">',
      '  </div>',
      '  <div class="media-picker-content">',
      '    <div class="media-picker-grid" id="media-picker-grid"></div>',
      '    <div class="media-picker-upload-zone" id="media-picker-upload" hidden>',
      '      <div class="media-picker-dropzone">',
      '        <p>' + escapeHtml(tr('Drag files here or click to upload')) + '</p>',
      '        <p class="media-picker-limit"></p>',
      '        <input type="file" class="media-picker-file-input" multiple>',
      '      </div>',
      '    </div>',
      '  </div>',
      '  <div class="media-picker-footer">',
      '    <button class="media-picker-load-more" hidden>' + escapeHtml(tr('Load more')) + '</button>',
      '    <div class="media-picker-selected-info"></div>',
      '    <button class="media-picker-insert button button--primary" disabled>' + escapeHtml(tr('Insert')) + '</button>',
      '  </div>',
      '</div>'
    ].join('\n');

    document.body.appendChild(overlay);
    modal = overlay;

    // Close button
    overlay.querySelector('.media-picker-close').addEventListener('click', close);

    // Click outside modal to close
    overlay.addEventListener('click', function(e) {
      if (e.target === overlay) close();
    });

    // Escape key to close
    document.addEventListener('keydown', function(e) {
      if (e.key === 'Escape' && modal && modal.style.display !== 'none') {
        close();
      }
    });

    // Tab switching
    overlay.querySelectorAll('.media-picker-tab').forEach(function(tab) {
      tab.addEventListener('click', function() {
        overlay.querySelectorAll('.media-picker-tab').forEach(function(t) {
          t.classList.remove('media-picker-tab--active');
        });
        tab.classList.add('media-picker-tab--active');
        var tabName = tab.getAttribute('data-tab');
        document.getElementById('media-picker-grid').style.display =
          tabName === 'browse' ? '' : 'none';
        document.getElementById('media-picker-upload').hidden = tabName !== 'upload';
        overlay.querySelector('.media-picker-toolbar').style.display =
          tabName === 'browse' ? '' : 'none';
      });
    });

    // Type filter
    overlay.querySelector('.media-picker-type-filter').addEventListener('change', function() {
      currentType = this.value;
      currentAfter = null;
      loadMedia(true);
    });

    // Search with debounce
    var searchTimeout;
    overlay.querySelector('.media-picker-search').addEventListener('input', function() {
      clearTimeout(searchTimeout);
      var val = this.value;
      searchTimeout = setTimeout(function() {
        currentSearch = val;
        currentAfter = null;
        loadMedia(true);
      }, 300);
    });

    // Load more
    overlay.querySelector('.media-picker-load-more').addEventListener('click', function() {
      loadMedia(false);
    });

    // Insert selected
    overlay.querySelector('.media-picker-insert').addEventListener('click', function() {
      var selected = overlay.querySelector('.media-picker-item--selected');
      if (selected && callback) {
        callback({
          id: selected.dataset.id,
          url: selected.dataset.url,
          filename: selected.dataset.filename,
          thumbnail_url: selected.dataset.thumbnail || selected.dataset.url,
          mime_type: selected.dataset.mime,
        });
      }
      close();
    });

    // Upload: dropzone and file input
    // Show what this person may upload before a file is chosen; the server
    // checks the upload again and its answer is the one that counts.
    Trovato.fetchJson('/file/upload-limit').then(function(found) {
      var note = overlay.querySelector('.media-picker-limit');
      if (note && found && found.max_size_text) {
        note.textContent = tr('Max {size}', { size: found.max_size_text });
      }
    }).catch(function() {});
    var dropzone = overlay.querySelector('.media-picker-dropzone');
    var fileInput = overlay.querySelector('.media-picker-file-input');

    dropzone.addEventListener('click', function() { fileInput.click(); });
    dropzone.addEventListener('dragover', function(e) {
      e.preventDefault();
      dropzone.classList.add('media-picker-dropzone--active');
    });
    dropzone.addEventListener('dragleave', function() {
      dropzone.classList.remove('media-picker-dropzone--active');
    });
    dropzone.addEventListener('drop', function(e) {
      e.preventDefault();
      dropzone.classList.remove('media-picker-dropzone--active');
      uploadFiles(e.dataTransfer.files);
    });
    fileInput.addEventListener('change', function() {
      uploadFiles(this.files);
      this.value = '';
    });
  }

  function loadMedia(replace) {
    if (!replace && loadingMore) return;
    var grid = document.getElementById('media-picker-grid');
    var mine = ++loads;
    loadingMore = !replace;
    if (replace) {
      grid.innerHTML =
        '<p class="media-picker-grid-message">' + escapeHtml(tr('Loading...')) + '</p>';
    }

    var params = new URLSearchParams();
    if (!replace && currentAfter) params.set('after', currentAfter);
    params.set('per_page', '24');
    if (currentType) params.set('type', currentType);
    if (currentSearch) params.set('q', currentSearch);

    Trovato.fetchJson('/api/v1/media/browse?' + params.toString())
      .then(function(data) {
        if (mine !== loads) return;
        loadingMore = false;
        if (replace) grid.innerHTML = '';
        var loadMore = modal.querySelector('.media-picker-load-more');

        if (data.data.length === 0 && replace) {
          grid.innerHTML =
            '<p class="media-picker-grid-message">' + escapeHtml(tr('No media found.')) + '</p>';
          currentAfter = null;
          loadMore.hidden = true;
          return;
        }

        data.data.forEach(function(item) {
          var card = document.createElement('div');
          card.className = 'media-picker-item';
          card.dataset.id = item.id;
          card.dataset.url = item.url;
          card.dataset.filename = item.filename;
          card.dataset.thumbnail = item.thumbnail_url || '';
          card.dataset.mime = item.mime_type;

          if (item.mime_type && item.mime_type.indexOf('image/') === 0 && item.thumbnail_url) {
            card.innerHTML =
              '<img src="' + escapeAttr(item.thumbnail_url) + '" alt="' +
              escapeAttr(item.filename) + '" loading="lazy">' +
              '<div class="media-picker-item__name">' +
              escapeHtml(item.filename) + '</div>';
          } else {
            var ext = item.filename.split('.').pop().toUpperCase();
            card.innerHTML =
              '<div class="media-picker-item__icon">' + escapeHtml(ext) + '</div>' +
              '<div class="media-picker-item__name">' + escapeHtml(item.filename) + '</div>';
          }

          card.addEventListener('click', function() {
            grid.querySelectorAll('.media-picker-item--selected').forEach(function(s) {
              s.classList.remove('media-picker-item--selected');
            });
            card.classList.add('media-picker-item--selected');
            modal.querySelector('.media-picker-insert').disabled = false;
            modal.querySelector('.media-picker-selected-info').textContent = item.filename;
          });

          grid.appendChild(card);
        });

        // Show/hide "Load more" button
        currentAfter = data.next || null;
        loadMore.hidden = !currentAfter;
      })
      .catch(function() {
        if (mine !== loads) return;
        loadingMore = false;
        if (replace) {
          grid.innerHTML =
            '<p class="media-picker-grid-message--error">' + escapeHtml(tr('Failed to load media.')) + '</p>';
        }
      });
  }

  // One file at a time: each upload spends the page's single-use CSRF token
  // and Trovato.fetch takes the next from its answer.
  function uploadFiles(files) {
    if (!files || files.length === 0) return;
    var queue = Array.from(files);
    var uploaded = false;

    function showBrowse() {
      modal.querySelectorAll('.media-picker-tab').forEach(function(t) {
        t.classList.remove('media-picker-tab--active');
      });
      modal.querySelector('[data-tab="browse"]').classList.add('media-picker-tab--active');
      document.getElementById('media-picker-grid').style.display = '';
      document.getElementById('media-picker-upload').hidden = true;
      modal.querySelector('.media-picker-toolbar').style.display = '';
      currentAfter = null;
      loadMedia(true);
    }

    function failed(message) {
      var dropzone = modal.querySelector('.media-picker-dropzone p');
      if (dropzone) {
        dropzone.textContent = message || tr('Upload failed. Please try again.');
        setTimeout(function() {
          dropzone.textContent = tr('Drag files here or click to upload');
        }, 3000);
      }
    }

    function next() {
      var file = queue.shift();
      if (!file) {
        if (uploaded) showBrowse();
        return;
      }
      var formData = new FormData();
      formData.append('file', file);
      Trovato.fetchJson('/file/upload', { method: 'POST', body: formData })
        .then(function(data) {
          if (data && data.success && data.file) {
            uploaded = true;
          } else {
            failed(data && data.message);
          }
        })
        .catch(function(err) { failed(err.message); })
        .then(next);
    }
    next();
  }

  function close() {
    if (modal) {
      modal.style.display = 'none';
      callback = null;
    }
  }

  function escapeHtml(s) {
    var d = document.createElement('div');
    d.textContent = s;
    return d.innerHTML;
  }

  function escapeAttr(s) {
    return s.replace(/&/g, '&amp;')
            .replace(/"/g, '&quot;')
            .replace(/</g, '&lt;')
            .replace(/>/g, '&gt;');
  }

  // Public API
  window.MediaPicker = {
    open: function(opts) {
      opts = opts || {};
      createModal();
      callback = opts.onSelect || function() {};
      currentType = opts.type || '';
      currentSearch = '';
      currentAfter = null;

      // Reset UI state
      modal.querySelector('.media-picker-type-filter').value = currentType;
      modal.querySelector('.media-picker-search').value = '';
      modal.querySelector('.media-picker-insert').disabled = true;
      modal.querySelector('.media-picker-selected-info').textContent = '';
      modal.querySelectorAll('.media-picker-tab').forEach(function(t) {
        t.classList.remove('media-picker-tab--active');
      });
      modal.querySelector('[data-tab="browse"]').classList.add('media-picker-tab--active');
      document.getElementById('media-picker-grid').style.display = '';
      document.getElementById('media-picker-upload').hidden = true;
      modal.querySelector('.media-picker-toolbar').style.display = '';

      modal.style.display = '';
      loadMedia(true);
    },
    close: close,
  };

  // Auto-bind "Browse media" buttons in file upload widgets, in those already
  // on the page and in what is added to it later ("Add another").
  var ready = new WeakSet();
  function initBrowseButtons() {
    document.querySelectorAll('.media-picker-browse').forEach(function(btn) {
      if (ready.has(btn)) return;
      ready.add(btn);
      btn.addEventListener('click', function() {
        var targetId = btn.dataset.target;
        var widget = btn.closest('.file-upload-widget');
        var hiddenInput = widget ? widget.querySelector('input[type="hidden"]') : null;
        var previewDiv = widget ? widget.querySelector('.file-upload-widget__preview') : null;
        var inputDiv = widget ? widget.querySelector('.file-upload-widget__input') : null;

        window.MediaPicker.open({
          onSelect: function(media) {
            if (hiddenInput) hiddenInput.value = media.id;
            if (previewDiv) {
              var nameSpan = previewDiv.querySelector('.file-upload-widget__filename');
              if (nameSpan) nameSpan.textContent = media.filename;

              // Show image preview for images
              var existingImg = previewDiv.querySelector('.file-upload-widget__image');
              if (existingImg) existingImg.remove();
              if (media.mime_type && media.mime_type.indexOf('image/') === 0) {
                var img = document.createElement('img');
                img.src = media.thumbnail_url || media.url;
                img.alt = media.filename;
                img.className = 'file-upload-widget__image';
                previewDiv.insertBefore(img, previewDiv.firstChild);
              }

              previewDiv.hidden = false;
            }
            if (inputDiv) inputDiv.hidden = true;
          },
        });
      });
    });
  }

  document.addEventListener('trovato:content', initBrowseButtons);
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initBrowseButtons);
  } else {
    initBrowseButtons();
  }
})();
