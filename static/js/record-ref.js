/**
 * Reference autocomplete — one script for both reference widgets: a
 * RecordReference field searches items by type and title, or category terms
 * by name for a `category_term` field; a CategoryReference field (the tag
 * picker) searches the tags of one category. The input names its endpoint in
 * `data-autocomplete-url` (the target type or category is appended), shows the
 * chosen result's label, and writes its uuid into the hidden field the form
 * posts.
 *
 * It is a combobox: the arrow keys go through the suggestions, Enter takes one,
 * Escape closes the list, and how many there are is said to a screen reader.
 *
 * Listeners are delegated from the document, so a slot added by "Add another"
 * after the page loaded works the same as the ones it was rendered with.
 */
(function () {
  'use strict';

  var DEBOUNCE_MS = 250;
  var MIN_CHARS = 2;

  /** Debounce helper. */
  function debounce(fn, ms) {
    var timer;
    return function () {
      var args = arguments;
      var ctx = this;
      clearTimeout(timer);
      timer = setTimeout(function () { fn.apply(ctx, args); }, ms);
    };
  }

  /**
   * The value of the form's `name` input, for a single or multi value field:
   * `name`, else its first value `name[0]`. A disabled (read-only) input
   * still has its value in the page.
   */
  function formValue(input, name) {
    var form = input.form;
    if (!form || !name) return '';
    var el = form.elements[name] || form.elements[name + '[0]'];
    if (!el) return '';
    // A RadioNodeList or several same-named inputs: the first value.
    if (typeof el.value !== 'string' && el.length) el = el[0];
    return (el && typeof el.value === 'string') ? el.value.trim() : '';
  }

  /**
   * The field context a search needs: which field of which type is being
   * edited (what lets a field that targets a media or a tag type be answered)
   * and, for category terms, the item when there is one and the current value
   * of the owner field when the field is limited to the item's owner. The
   * server decides from these whether this editor may be offered terms, and
   * which.
   *
   * `owner` is sent whenever the field has an owner field at all, blank or
   * not: its absence and its emptiness mean different things to the server,
   * which cannot otherwise tell "the owner field is empty" from "this
   * request says nothing about an owner."
   */
  function context(input) {
    var params = '';
    var add = function (key, value) {
      if (value) params += '&' + key + '=' + encodeURIComponent(value);
    };
    add('item_type', input.getAttribute('data-item-type'));
    add('field', input.getAttribute('data-field'));
    add('item', input.getAttribute('data-item'));
    var ownerField = input.getAttribute('data-owner-field');
    if (ownerField) {
      params += '&owner=' + encodeURIComponent(formValue(input, ownerField));
    }
    return params;
  }

  /** Whether `input` is limited to an owner field that is currently empty. */
  function ownerFieldEmpty(input) {
    var ownerField = input.getAttribute('data-owner-field');
    return !!ownerField && !formValue(input, ownerField);
  }

  var DEFAULT_URL = '/api/v1/items/autocomplete?type=';
  var SELECTOR = '.record-ref-autocomplete';

  /** Fetch autocomplete results from the input's endpoint: the item
   * endpoint answers a page (`{data: [...]}`), the tag endpoint a list. */
  function fetchResults(targetType, query, input, callback) {
    var url = (input.getAttribute('data-autocomplete-url') || DEFAULT_URL) +
      encodeURIComponent(targetType) +
      '&q=' + encodeURIComponent(query) +
      '&limit=10';
    url += context(input);

    Trovato.fetchJson(url)
      .then(function (page) {
        callback(Array.isArray(page) ? page : ((page && page.data) || []));
      })
      .catch(function () { callback([]); });
  }

  /** `source` in the page's language, `{name}` places filled from `args`. */
  function text(source, args) {
    return window.trovatoText ? window.trovatoText(source, args) : source;
  }

  /**
   * Make `input` a combobox (WAI-ARIA 1.2, list autocomplete): said by the
   * script and not by the page, since without the script it is a plain box.
   * A slot "Add another" adds is made one when it is first used.
   */
  function enhance(input) {
    var parts = partsOf(input);
    if (!parts || input.getAttribute('role') === 'combobox') return;
    var list = parts.resultsEl;
    list.setAttribute('role', 'listbox');
    list.setAttribute('aria-label', text('Suggestions'));
    input.setAttribute('role', 'combobox');
    input.setAttribute('aria-autocomplete', 'list');
    input.setAttribute('aria-expanded', 'false');
    input.setAttribute('aria-controls', list.id);
  }

  /** Say `words` to a screen reader, politely. */
  function say(words) {
    if (words) Trovato.announce(words);
  }

  function open(resultsEl, input) {
    // As wide as its box, which may be narrower than the field.
    resultsEl.style.width = input.offsetWidth + 'px';
    resultsEl.style.display = 'block';
    input.setAttribute('aria-expanded', 'true');
  }

  function close(resultsEl, input) {
    resultsEl.style.display = 'none';
    input.setAttribute('aria-expanded', 'false');
    input.removeAttribute('aria-activedescendant');
  }

  function isOpen(resultsEl) {
    return resultsEl.style.display === 'block';
  }

  function options(resultsEl) {
    return Array.prototype.slice.call(resultsEl.querySelectorAll('[role="option"]'));
  }

  /** Make `option` the one Enter chooses; none when null. */
  function mark(resultsEl, input, option) {
    options(resultsEl).forEach(function (other) {
      other.setAttribute('aria-selected', other === option ? 'true' : 'false');
    });
    if (!option) {
      input.removeAttribute('aria-activedescendant');
      return;
    }
    input.setAttribute('aria-activedescendant', option.id);
    option.scrollIntoView({ block: 'nearest' });
  }

  function marked(resultsEl) {
    return resultsEl.querySelector('[role="option"][aria-selected="true"]');
  }

  /** The choices a form offers for the same value without the script. */
  function clearListed(input) {
    var name = input.getAttribute('data-listed');
    if (!name || !input.form) return;
    var radios = input.form.querySelectorAll('input[type="radio"]');
    for (var i = 0; i < radios.length; i++) {
      if (radios[i].name === name) radios[i].checked = false;
    }
  }

  /** Take `option` as the field's value. */
  function choose(option, input) {
    var parts = partsOf(input);
    var hidden = document.getElementById(parts.hiddenFieldId);
    if (hidden) hidden.value = option.getAttribute('data-id');
    input.value = option.getAttribute('data-title');
    clearListed(input);
    close(parts.resultsEl, input);
    say(text('{title} chosen', { title: input.value }));
  }

  /** Show results dropdown. */
  function showResults(resultsEl, items, input) {
    resultsEl.innerHTML = '';
    if (items.length === 0) {
      close(resultsEl, input);
      say(text('Nothing found'));
      return;
    }

    items.forEach(function (item, i) {
      var div = document.createElement('div');
      div.className = 'record-ref-result';
      div.id = resultsEl.id + '_' + i;
      div.setAttribute('role', 'option');
      div.setAttribute('aria-selected', 'false');
      div.setAttribute('data-id', item.id);
      div.setAttribute('data-title', item.title);
      div.textContent = item.title;
      // What tells two results with one title apart.
      if (item.detail) {
        var detail = document.createElement('span');
        detail.className = 'record-ref-detail';
        detail.textContent = item.detail;
        div.appendChild(document.createTextNode(' '));
        div.appendChild(detail);
      }
      div.addEventListener('mousedown', function (e) {
        // Before the box loses the focus.
        e.preventDefault();
        choose(div, input);
      });
      resultsEl.appendChild(div);
    });

    open(resultsEl, input);
    mark(resultsEl, input, null);
    say(items.length === 1
      ? text('1 suggestion. Use the arrow keys to choose it.')
      : text('{count} suggestions. Use the arrow keys to choose one.', { count: items.length }));
  }

  /** Show a short hint in place of results, e.g. while an owner field a term
   * search depends on is empty. */
  function showHint(resultsEl, words, input) {
    resultsEl.innerHTML = '';
    var div = document.createElement('div');
    div.className = 'record-ref-hint';
    // Nothing to choose: the box is no open list.
    div.setAttribute('role', 'presentation');
    div.textContent = words;
    resultsEl.appendChild(div);
    resultsEl.style.display = 'block';
    say(words);
    input.removeAttribute('aria-activedescendant');
  }

  /** The pieces an input works with, or null when it is not complete. An input
   * with an endpoint of its own may search every type there. */
  function partsOf(input) {
    var targetType = input.getAttribute('data-target-type') || '';
    var hiddenFieldId = input.getAttribute('data-hidden-field');
    var resultsEl = document.getElementById(hiddenFieldId + '_results');
    if (!resultsEl || (!targetType && !input.getAttribute('data-autocomplete-url'))) return null;
    return { targetType: targetType, hiddenFieldId: hiddenFieldId, resultsEl: resultsEl };
  }

  function search(input) {
    var parts = partsOf(input);
    if (!parts) return;
    if (ownerFieldEmpty(input)) {
      showHint(parts.resultsEl, input.getAttribute('data-owner-hint') || 'Choose the owner first', input);
      return;
    }
    var q = input.value.trim();
    if (q.length < MIN_CHARS) {
      close(parts.resultsEl, input);
      return;
    }
    fetchResults(parts.targetType, q, input, function (items) {
      // A slower answer for an older query must not replace a newer one, nor
      // open the list of a box that was left.
      if (input.value.trim() === q && document.activeElement === input) {
        showResults(parts.resultsEl, items, input);
      }
    });
  }

  /** `search`, debounced per input. */
  function debounced(input) {
    if (!input._recordRefSearch) {
      input._recordRefSearch = debounce(function () { search(input); }, DEBOUNCE_MS);
    }
    input._recordRefSearch();
  }

  function target(e) {
    return e.target && e.target.closest ? e.target.closest(SELECTOR) : null;
  }

  document.addEventListener('input', function (e) {
    var input = target(e);
    if (!input) return;
    // Clear the hidden field when user edits (forces re-selection)
    var hidden = document.getElementById(input.getAttribute('data-hidden-field'));
    if (hidden) hidden.value = '';
    enhance(input);
    clearListed(input);
    debounced(input);
  });

  document.addEventListener('focusin', function (e) {
    var input = target(e);
    if (!input) return;
    enhance(input);
    // A box whose value is chosen has nothing to look for.
    var hidden = document.getElementById(input.getAttribute('data-hidden-field'));
    if (ownerFieldEmpty(input) ||
        (input.value.trim().length >= MIN_CHARS && !(hidden && hidden.value))) {
      debounced(input);
    }
  });

  document.addEventListener('keydown', function (e) {
    var input = target(e);
    var parts = input && partsOf(input);
    if (!parts || e.isComposing) return;
    var list = parts.resultsEl;
    var all = isOpen(list) ? options(list) : [];
    if (!all.length) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        search(input);
      }
      return;
    }
    var at = all.indexOf(marked(list));
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      mark(list, input, all[(at + 1) % all.length]);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      mark(list, input, all[at <= 0 ? all.length - 1 : at - 1]);
    } else if (e.key === 'Enter' && at >= 0) {
      // Chooses, and does not send the form.
      e.preventDefault();
      choose(all[at], input);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      close(list, input);
    } else if (e.key === 'Tab') {
      close(list, input);
    }
  });

  /** Every box the page came with is a combobox from the start. */
  function init() {
    var inputs = document.querySelectorAll(SELECTOR);
    for (var i = 0; i < inputs.length; i++) enhance(inputs[i]);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }

  document.addEventListener('focusout', function (e) {
    var input = target(e);
    var parts = input && partsOf(input);
    if (!parts) return;
    // Delay hide to allow mousedown on results
    setTimeout(function () {
      if (document.activeElement !== input) close(parts.resultsEl, input);
    }, 200);
  });
})();
