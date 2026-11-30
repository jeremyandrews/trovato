/**
 * AI Assist — inline text operations for content editing forms.
 *
 * Attaches to `.ai-assist-btn` buttons injected by the trovato_ai plugin's
 * tap_form_alter. Each button shows a popover with operations (rewrite,
 * expand, shorten, translate, tone). The selected operation sends the field
 * value to POST /api/v1/ai/assist and shows a preview for accept/reject.
 */
(function () {
  'use strict';

  var tr = function (source, args) {
    return window.trovatoText ? window.trovatoText(source, args) : String(source).replace(/\{([a-z_]+)\}/g, function (m, k) { return args && Object.prototype.hasOwnProperty.call(args, k) ? String(args[k]) : m; });
  };

  // Labels are functions so each is translated when shown, not at load.
  var OPERATIONS = [
    { id: 'rewrite',   label: function () { return tr('Rewrite'); },     desc: function () { return tr('Improve clarity and flow'); } },
    { id: 'expand',    label: function () { return tr('Expand'); },      desc: function () { return tr('Add more detail'); } },
    { id: 'shorten',   label: function () { return tr('Shorten'); },     desc: function () { return tr('Reduce to key points'); } },
    { id: 'translate', label: function () { return tr('Translate'); },   desc: function () { return tr('Translate to another language'); } },
    { id: 'tone',      label: function () { return tr('Adjust Tone'); }, desc: function () { return tr('Change the writing tone'); } }
  ];

  // `value` is sent to the server as is; `label` is what the button shows.
  var LANGUAGES = [
    { value: 'English',    label: function () { return tr('English'); } },
    { value: 'Spanish',    label: function () { return tr('Spanish'); } },
    { value: 'French',     label: function () { return tr('French'); } },
    { value: 'German',     label: function () { return tr('German'); } },
    { value: 'Italian',    label: function () { return tr('Italian'); } },
    { value: 'Portuguese', label: function () { return tr('Portuguese'); } },
    { value: 'Japanese',   label: function () { return tr('Japanese'); } },
    { value: 'Chinese',    label: function () { return tr('Chinese'); } },
    { value: 'Arabic',     label: function () { return tr('Arabic'); } },
    { value: 'Korean',     label: function () { return tr('Korean'); } }
  ];
  var TONES = [
    { value: 'formal',       label: function () { return tr('formal'); } },
    { value: 'casual',       label: function () { return tr('casual'); } },
    { value: 'technical',    label: function () { return tr('technical'); } },
    { value: 'friendly',     label: function () { return tr('friendly'); } },
    { value: 'professional', label: function () { return tr('professional'); } },
    { value: 'academic',     label: function () { return tr('academic'); } }
  ];

  /** Create the popover element for a given field. */
  function createPopover(fieldName) {
    var popover = document.createElement('div');
    popover.className = 'ai-assist-popover';
    popover.setAttribute('data-field', fieldName);

    var header = document.createElement('div');
    header.className = 'ai-assist-header';
    header.textContent = tr('AI Assist');

    var closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'ai-assist-close';
    closeBtn.textContent = '\u00d7';
    closeBtn.addEventListener('click', function () { popover.remove(); });
    header.appendChild(closeBtn);
    popover.appendChild(header);

    var opList = document.createElement('div');
    opList.className = 'ai-assist-operations';
    OPERATIONS.forEach(function (op) {
      var btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'ai-assist-op';
      btn.setAttribute('data-op', op.id);
      var strong = document.createElement('strong');
      strong.textContent = op.label();
      var small = document.createElement('small');
      small.textContent = op.desc();
      btn.appendChild(strong);
      btn.appendChild(document.createElement('br'));
      btn.appendChild(small);
      btn.addEventListener('click', function () {
        handleOperation(popover, fieldName, op.id);
      });
      opList.appendChild(btn);
    });
    popover.appendChild(opList);

    return popover;
  }

  /** Handle an operation selection. */
  function handleOperation(popover, fieldName, operation) {
    var field = document.querySelector('[name="' + fieldName + '"]');
    if (!field) return;

    var text = field.value;
    if (!text.trim()) {
      showError(popover, tr('Field is empty — nothing to transform.'));
      return;
    }

    // For translate and tone, show sub-options first
    if (operation === 'translate') {
      showSubOptions(popover, fieldName, operation, LANGUAGES, tr('Select language:'));
      return;
    }
    if (operation === 'tone') {
      showSubOptions(popover, fieldName, operation, TONES, tr('Select tone:'));
      return;
    }

    executeAssist(popover, fieldName, operation, {});
  }

  /** Show sub-option selector (language or tone). */
  function showSubOptions(popover, fieldName, operation, options, label) {
    var ops = popover.querySelector('.ai-assist-operations');
    if (ops) ops.style.display = 'none';

    var existing = popover.querySelector('.ai-assist-subopts');
    if (existing) existing.remove();

    var container = document.createElement('div');
    container.className = 'ai-assist-subopts';

    var title = document.createElement('div');
    title.className = 'ai-assist-subtitle';
    title.textContent = label;
    container.appendChild(title);

    options.forEach(function (opt) {
      var btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'ai-assist-subopt';
      btn.textContent = opt.label();
      btn.addEventListener('click', function () {
        var extra = {};
        if (operation === 'translate') extra.language = opt.value;
        if (operation === 'tone') extra.tone = opt.value;
        executeAssist(popover, fieldName, operation, extra);
      });
      container.appendChild(btn);
    });

    var back = document.createElement('button');
    back.type = 'button';
    back.className = 'ai-assist-back';
    back.textContent = '\u2190 ' + tr('Back');
    back.addEventListener('click', function () {
      container.remove();
      if (ops) ops.style.display = '';
    });
    container.appendChild(back);

    popover.appendChild(container);
  }

  /** Execute the AI assist request. */
  function executeAssist(popover, fieldName, operation, extra) {
    var field = document.querySelector('[name="' + fieldName + '"]');
    if (!field) return;

    showLoading(popover);

    var body = {
      text: field.value,
      operation: operation
    };
    if (extra.language) body.language = extra.language;
    if (extra.tone) body.tone = extra.tone;

    Trovato.fetchJson('/api/v1/ai/assist', { method: 'POST', json: body })
      .then(function (data) {
        showPreview(popover, fieldName, data.result, field.value);
      })
      .catch(function (err) {
        showError(popover, err.message || tr('AI request failed'));
      });
  }

  /** Show loading indicator. */
  function showLoading(popover) {
    clearContent(popover);
    var loading = document.createElement('div');
    loading.className = 'ai-assist-loading';
    loading.textContent = tr('Generating…');
    popover.appendChild(loading);
  }

  /** Show the AI result with accept/reject buttons. */
  function showPreview(popover, fieldName, result, original) {
    clearContent(popover);

    var preview = document.createElement('div');
    preview.className = 'ai-assist-preview';

    var text = document.createElement('div');
    text.className = 'ai-assist-preview-text';
    text.textContent = result;
    preview.appendChild(text);

    var actions = document.createElement('div');
    actions.className = 'ai-assist-actions';

    var accept = document.createElement('button');
    accept.type = 'button';
    accept.className = 'ai-assist-accept';
    accept.textContent = tr('Accept');
    accept.addEventListener('click', function () {
      var field = document.querySelector('[name="' + fieldName + '"]');
      if (field) {
        field.value = result;
        field.dispatchEvent(new Event('input', { bubbles: true }));
      }
      popover.remove();
    });

    var reject = document.createElement('button');
    reject.type = 'button';
    reject.className = 'ai-assist-reject';
    reject.textContent = tr('Reject');
    reject.addEventListener('click', function () {
      popover.remove();
    });

    actions.appendChild(accept);
    actions.appendChild(reject);
    preview.appendChild(actions);
    popover.appendChild(preview);
  }

  /** Show an error message. */
  function showError(popover, message) {
    clearContent(popover);
    var err = document.createElement('div');
    err.className = 'ai-assist-error';
    err.textContent = message;

    var dismiss = document.createElement('button');
    dismiss.type = 'button';
    dismiss.className = 'ai-assist-dismiss';
    dismiss.textContent = tr('Dismiss');
    dismiss.addEventListener('click', function () { popover.remove(); });

    popover.appendChild(err);
    popover.appendChild(dismiss);
  }

  /** Remove dynamic content from popover (keep header). */
  function clearContent(popover) {
    var children = Array.from(popover.children);
    children.forEach(function (child) {
      if (!child.classList.contains('ai-assist-header')) {
        child.remove();
      }
    });
  }

  /** Initialize: attach click handlers to all AI assist buttons. */
  function init() {
    document.addEventListener('click', function (e) {
      var btn = e.target.closest('.ai-assist-btn');
      if (!btn) return;

      e.preventDefault();

      // Remove any existing popover
      var existing = document.querySelector('.ai-assist-popover');
      if (existing) existing.remove();

      var fieldName = btn.getAttribute('data-field');
      var popover = createPopover(fieldName);

      // Position relative to the button
      btn.parentNode.style.position = 'relative';
      btn.parentNode.appendChild(popover);
    });

    // Close popover on Escape
    document.addEventListener('keydown', function (e) {
      if (e.key === 'Escape') {
        var popover = document.querySelector('.ai-assist-popover');
        if (popover) popover.remove();
      }
    });
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
