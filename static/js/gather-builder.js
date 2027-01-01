/**
 * Gather query builder — block-based UI for composing Gather queries.
 *
 * Manages filter, sort, and relationship blocks on the gather admin
 * form, syncing state to hidden JSON inputs (#definition_json and
 * #display_json) for server-side persistence. Provides live preview
 * via AJAX POST to /api/v1/gather/query.
 *
 * Every word this script puts on the page, the option lists included, comes
 * from the translated <script type="application/json"> element with
 * id="gather-i18n" (B253): none of it is a literal here.
 */
(function () {
    'use strict';

    function readJson(id) {
        var el = document.getElementById(id);
        if (!el) return null;
        try { return JSON.parse(el.textContent); } catch (e) { return null; }
    }

    /** Replace each `{name}` in `template` with `values[name]`. */
    function fillTemplate(template, values) {
        return template.replace(/\{(\w+)\}/g, function (match, name) {
            return Object.prototype.hasOwnProperty.call(values, name) ? values[name] : match;
        });
    }

    // -------------------------------------------------------------------------
    // Constants
    // -------------------------------------------------------------------------

    var I18N = readJson('gather-i18n') || { operators: [], join_types: [], sort_directions: [], strings: {} };

    var OPERATORS = I18N.operators;

    var JOIN_TYPES = I18N.join_types;

    var SORT_DIRECTIONS = I18N.sort_directions;
    // The direction select's value for "In the order listed" (`as_listed`).
    var LISTED = 'listed';

    // The engine's limits (`GatherService::validate_relationships`): joins,
    // semi joins, and how deep a semi join may nest inside another.
    var MAX_JOINS = 3;
    var MAX_EXISTS = 8;
    var MAX_EXISTS_NESTING = 3;

    // The tables a relationship may reach, with the columns a gather may
    // read (`null`: any), and the server's own validation messages when this
    // page shows a refused save.
    var TABLES = I18N.tables || [];
    var SERVER_ERRORS = I18N.errors || [];

    var STAGE_AWARE_TABLES = { item: true };

    // Operators whose value is a list (one value per line or comma
    // separated), not a single value.
    var LIST_OPERATORS = { in: true, not_in: true, has_any_tag: true, has_all_tags: true };

    // Operators that take no value at all.
    var NO_VALUE_OPERATORS = { is_null: true, is_not_null: true, exists: true, not_exists: true };

    // Operators that test a relationship of the kind "only when a matching row
    // exists": their field is that relationship's name.
    var EXISTS_OPERATORS = { exists: true, not_exists: true };

    // The operators a filter on a related table may use (the engine's
    // `is_column_comparison`).
    var COLUMN_OPERATORS = {
        equals: true, not_equals: true, contains: true, starts_with: true, ends_with: true,
        greater_than: true, less_than: true, greater_or_equal: true, less_or_equal: true,
        in: true, not_in: true, is_null: true, is_not_null: true
    };

    // The bare-string spellings `ContextualValue`'s unit variants serialize
    // as (`crates/kernel/src/gather/types.rs`). A fixed value typed as one of
    // these would silently read back as that contextual value, not as the
    // literal text, so the form refuses it (B279).
    var RESERVED_CONTEXTUAL_KEYWORDS = ['current_item', 'current_user', 'current_time', 'current_date'];

    // A string starting with this reads back as "a field of this item"
    // (`ContextualValue::CurrentItemField`), so a fixed value may not either.
    var CURRENT_ITEM_FIELD_PREFIX = 'current_item.fields.';

    /** Whether the fixed text `text`, stored as is, would read back as a contextual value. */
    function readsAsContextual(text) {
        return RESERVED_CONTEXTUAL_KEYWORDS.indexOf(text) !== -1
            || (text.indexOf(CURRENT_ITEM_FIELD_PREFIX) === 0 && text.length > CURRENT_ITEM_FIELD_PREFIX.length);
    }

    /**
     * `JSON.parse`, keeping an integer too large for a JavaScript number
     * exactly as written (`JSON.rawJSON`, where the browser has it): the
     * engine stores 64 bit integers, and a filter value read into a double
     * would be saved back rounded.
     */
    function parseJsonExact(text) {
        if (typeof JSON.rawJSON !== 'function') return JSON.parse(text);
        return JSON.parse(text, function (key, value, context) {
            if (typeof value === 'number' && !Number.isSafeInteger(value) && context
                && typeof context.source === 'string' && /^-?\d+$/.test(context.source)) {
                return JSON.rawJSON(context.source);
            }
            return value;
        });
    }

    /** Whether `v` is a number kept verbatim by [`parseJsonExact`]. */
    function isRawNumber(v) {
        return typeof JSON.isRawJSON === 'function' && JSON.isRawJSON(v);
    }

    // Refreshers the base-table listener calls so every filter row's operator
    // list drops (or restores) `semantic_similarity` when the table changes.
    var operatorSelectRefreshers = [];

    // Every select that names a relationship (a filter or sort's "Table", an
    // "exists" filter's field, a relationship's "Joins from"). Each keeps the
    // name it stands for in `desired`, so renaming a relationship carries the
    // selections with it, and a name that is not an option is not lost.
    var aliasControls = [];

    /** A relationship's mode, `join` when it names none. */
    function modeOf(rel) {
        return rel.mode === 'exists' ? 'exists' : 'join';
    }

    /** The names of the relationships of `mode` that have one. */
    function aliasesOfMode(mode) {
        return definition.relationships
            .filter(function (r) { return modeOf(r) === mode && r.name; })
            .map(function (r) { return r.name; });
    }

    /** Whether the definition has a relationship of the kind "only when a matching row exists". */
    function hasExistsRelationship() {
        return definition.relationships.some(function (r) { return modeOf(r) === 'exists'; });
    }

    /** Option data for a select naming the base table (value `''`) and `aliases`. */
    function aliasOptions(aliases, includeBase) {
        var options = [];
        if (includeBase) options.push({ value: '', label: definition.base_table });
        aliases.forEach(function (a) { options.push({ value: a, label: a }); });
        return options;
    }

    /** Whether a relationship of any mode is called `name`. */
    function relationshipExists(name) {
        return definition.relationships.some(function (r) { return r.name === name; });
    }

    /** The exists relationships a filter can test: those not nested in another. */
    function topLevelExistsAliases() {
        return definition.relationships
            .filter(function (r) {
                if (modeOf(r) !== 'exists' || !r.name) return false;
                var parent = definition.relationships.filter(function (p) { return p.name === r.local_table; })[0];
                return !parent || modeOf(parent) !== 'exists';
            })
            .map(function (r) { return r.name; });
    }

    /** Fill `select` with `options`, selecting `select.desired`. */
    function fillAliasSelect(select, options) {
        // A name stored by the definition that names no relationship stays
        // selectable, so Save never rewrites it. Any other name the select
        // cannot offer (a renamed or removed relationship, one whose mode
        // changed) falls back to the first option.
        if (select.storedUnknown && select.desired === select.storedName
            && !options.some(function (o) { return o.value === select.desired; })) {
            options = options.concat([{ value: select.desired, label: select.desired }]);
        }
        if (select.desired !== '' && !options.some(function (o) { return o.value === select.desired; })) {
            select.desired = options.length > 0 ? options[0].value : '';
        }
        select.innerHTML = '';
        options.forEach(function (o) {
            var opt = document.createElement('option');
            opt.value = o.value;
            opt.textContent = o.label;
            if (o.disabled) opt.disabled = true;
            select.appendChild(opt);
        });
        select.value = select.desired;
    }

    /**
     * Register `select` as naming a relationship; `options()` gives its
     * current option data.
     */
    function registerAliasSelect(select, desired, options) {
        select.desired = desired;
        select.optionsFn = options;
        select.addEventListener('change', function () { select.desired = select.value; });
        aliasControls.push(select);
        select.innerHTML = '';
        options().forEach(function (o) {
            var opt = document.createElement('option');
            opt.value = o.value;
            opt.textContent = o.label;
            select.appendChild(opt);
        });
        select.value = desired;
        return select;
    }

    /** A relationship was renamed: selections that named it follow. */
    function renameAlias(oldName, newName) {
        if (!oldName || oldName === newName) return;
        aliasControls.forEach(function (select) {
            if (select.desired === oldName) select.desired = newName;
        });
    }

    /** Re-fill every alias select and operator list after a relationship changed. */
    function refreshRelationshipDependents() {
        aliasControls = aliasControls.filter(function (select) { return select.isConnected; });
        aliasControls.forEach(function (select) {
            if (select.storedUnknown === undefined) {
                select.storedName = select.desired;
                select.storedUnknown = select.desired !== '' && !relationshipExists(select.desired);
            }
            fillAliasSelect(select, select.optionsFn());
        });
        operatorSelectRefreshers = operatorSelectRefreshers.filter(function (refresh) { return refresh(); });
    }

    /**
     * Write `value` to `key` of `obj`. `''` is the base table: the key is
     * dropped, unless the stored one already spelled the base table out.
     */
    function writeAliasKey(obj, loaded, key, value) {
        if (value !== '') {
            obj[key] = value;
        } else if (loaded[key] !== definition.base_table) {
            delete obj[key];
        }
    }

    // -------------------------------------------------------------------------
    // State
    // -------------------------------------------------------------------------

    var definition = {
        base_table: 'item',
        filters: [],
        sorts: [],
        relationships: [],
        includes: {},
        fields: [],
        stage_aware: true
    };

    var display = {
        format: 'table',
        items_per_page: null,
        pager: { enabled: true, show_count: false, style: 'full', zero_based: false },
        empty_text: '',
        no_matches_text: null,
        page_sizes: null,
        canonical_url: ''
    };

    // DOM references (populated in init)
    var definitionInput;
    var displayInput;
    var filtersContainer;
    var sortsContainer;
    var relationshipsContainer;
    var includesContainer;
    var addFilterBtn;
    var addSortBtn;
    var addRelationshipBtn;
    var addIncludeBtn;
    var previewBtn;
    var previewResults;
    var baseTableSelect;
    var displaySpreadSelect;
    var displayRowSelect;
    var cardLinkCheckbox;
    var noMatchesTextInput;
    var pageSizesInput;
    var pageSizesAllCheckbox;
    var itemsPerPageInput;
    var emptyTextInput;
    var canonicalUrlInput;
    var pagerEnabledCheckbox;
    var pagerShowCountCheckbox;
    var pagerZeroBasedCheckbox;
    var feedSettings;
    var feedItemsInput;
    var feedFullContentCheckbox;

    // Preview debounce timer
    var previewTimer = null;

    // -------------------------------------------------------------------------
    // Initialization
    // -------------------------------------------------------------------------

    function init() {
        // Locate DOM elements
        definitionInput        = document.getElementById('definition_json');
        displayInput           = document.getElementById('display_json');
        filtersContainer       = document.getElementById('filters-container');
        sortsContainer         = document.getElementById('sorts-container');
        relationshipsContainer = document.getElementById('relationships-container');
        includesContainer      = document.getElementById('includes-container');
        addFilterBtn           = document.getElementById('add-filter');
        addSortBtn             = document.getElementById('add-sort');
        addRelationshipBtn     = document.getElementById('add-relationship');
        addIncludeBtn          = document.getElementById('add-include');
        previewBtn             = document.getElementById('preview-btn');
        previewResults         = document.getElementById('preview-results');
        baseTableSelect        = document.getElementById('base_table');
        displaySpreadSelect    = document.getElementById('display_spread');
        displayRowSelect       = document.getElementById('display_row');
        cardLinkCheckbox       = document.getElementById('row_card_link');
        noMatchesTextInput     = document.getElementById('no_matches_text');
        pageSizesInput         = document.getElementById('page_sizes');
        pageSizesAllCheckbox   = document.getElementById('page_sizes_all');
        itemsPerPageInput      = document.getElementById('items_per_page');
        emptyTextInput         = document.getElementById('empty_text');
        canonicalUrlInput      = document.getElementById('canonical_url');
        pagerEnabledCheckbox   = document.getElementById('pager_enabled');
        pagerShowCountCheckbox = document.getElementById('pager_show_count');
        pagerZeroBasedCheckbox = document.getElementById('pager_zero_based');
        feedSettings           = document.getElementById('feed-settings');
        feedItemsInput         = document.getElementById('feed_items');
        feedFullContentCheckbox = document.getElementById('feed_full_content');

        // Bail if the form is not present on this page
        if (!definitionInput || !displayInput) return;

        // Hydrate state from hidden inputs
        hydrateState();

        // Render existing blocks
        renderAllBlocks();

        // Sync display fields from state into their inputs
        syncDisplayFieldsFromState();

        // Bind event listeners
        bindAddButtons();
        bindDisplayListeners();
        bindBaseTableListener();
        bindPreviewButton();
        bindFormSubmit();
    }

    /** Copy each key of `stored` that `state` does not have onto `state`. */
    function carryUnedited(stored, state) {
        Object.keys(stored).forEach(function (key) {
            if (!Object.prototype.hasOwnProperty.call(state, key)) {
                state[key] = stored[key];
            }
        });
    }

    function hydrateState() {
        try {
            var defVal = definitionInput.value;
            if (defVal && defVal !== '{}') {
                var parsed = parseJsonExact(defVal);
                definition.base_table    = parsed.base_table    || definition.base_table;
                definition.filters       = parsed.filters       || [];
                definition.sorts         = parsed.sorts         || [];
                definition.relationships = parsed.relationships || [];
                definition.includes      = parsed.includes      || {};
                definition.fields        = parsed.fields        || [];
                definition.stage_aware   = parsed.stage_aware !== undefined ? parsed.stage_aware : (STAGE_AWARE_TABLES[definition.base_table] || false);
                // Not edited here, but kept: dropping it on save would make a
                // gather that requires a permission public.
                if (parsed.access) { definition.access = parsed.access; }
                // Not shown here either, but carried, so the preview runs the
                // whole definition. The server refuses to save one carrying
                // them, because this form cannot show what it would save.
                ['filter_groups', 'group_by', 'aggregates', 'having', 'distinct'].forEach(function (key) {
                    if (parsed[key] !== undefined) { definition[key] = parsed[key]; }
                });
                // Every other stored key this form does not edit (B58: a
                // record type), carried as it is: the definition is saved
                // whole, so a key left out here would be erased.
                carryUnedited(parsed, definition);
            }
        } catch (e) {
            // Keep defaults on parse error
        }

        try {
            var dispVal = displayInput.value;
            if (dispVal && dispVal !== '{}') {
                var parsed = JSON.parse(dispVal);
                display.format         = parsed.format         || display.format;
                display.items_per_page = parsed.items_per_page || null;
                display.empty_text     = parsed.empty_text !== undefined ? parsed.empty_text : display.empty_text;
                display.no_matches_text = parsed.no_matches_text || null;
                display.page_sizes     = parsed.page_sizes || null;
                display.canonical_url  = parsed.canonical_url !== undefined ? parsed.canonical_url : display.canonical_url;
                if (parsed.pager) {
                    display.pager.enabled    = parsed.pager.enabled !== undefined ? parsed.pager.enabled : display.pager.enabled;
                    display.pager.show_count = parsed.pager.show_count !== undefined ? parsed.pager.show_count : display.pager.show_count;
                    display.pager.style      = parsed.pager.style || display.pager.style;
                    display.pager.zero_based = parsed.pager.zero_based === true;
                }
                // The feed, when the gather has one: its item count and full text
                // are edited here, the rest kept as stored.
                if (parsed.feed) {
                    display.feed = parsed.feed;
                }
                // Routes, header and footer, and anything newer: not edited
                // here, kept as stored (B58), so the preview shows them too.
                carryUnedited(parsed, display);
                // A gather saved before spreads keeps only its format until
                // a spread or one of its settings is chosen here: the format
                // is read as a spread when drawn (docs/design/display.md,
                // section 4), and a list of items read that way keeps the
                // theme's post_list shape, which a stored spread replaces.
            }
        } catch (e) {
            // Keep defaults on parse error
        }
    }

    /**
     * Push current display state values into the visible form controls
     * so the UI matches whatever was persisted in the hidden input.
     */
    function syncDisplayFieldsFromState() {
        if (displaySpreadSelect) {
            displaySpreadSelect.value = display.spread ? display.spread.name
                : (SPREAD_OF_FORMAT[display.format] || 'table');
        }
        if (displayRowSelect) {
            displayRowSelect.value = !display.row ? ''
                : (display.row.fields ? 'fields' : (display.row.lens ? 'lens:' + display.row.lens : ''));
        }
        showSpreadSettings();
        if (itemsPerPageInput)      itemsPerPageInput.value      = display.items_per_page || '';
        if (emptyTextInput)         emptyTextInput.value         = display.empty_text;
        syncCardLink();
        if (noMatchesTextInput)     noMatchesTextInput.value     = display.no_matches_text || '';
        if (pageSizesInput)         pageSizesInput.value         = display.page_sizes ? (display.page_sizes.sizes || []).join(', ') : '';
        if (pageSizesAllCheckbox)   pageSizesAllCheckbox.checked = !!(display.page_sizes && display.page_sizes.all);
        if (canonicalUrlInput)      canonicalUrlInput.value      = display.canonical_url;
        if (pagerEnabledCheckbox)   pagerEnabledCheckbox.checked = display.pager.enabled;
        if (pagerShowCountCheckbox) pagerShowCountCheckbox.checked = display.pager.show_count;
        if (pagerZeroBasedCheckbox) pagerZeroBasedCheckbox.checked = display.pager.zero_based;
        if (feedSettings) {
            feedSettings.hidden = !display.feed;
            if (display.feed) {
                if (feedItemsInput) feedItemsInput.value = display.feed.items || 20;
                if (feedFullContentCheckbox) feedFullContentCheckbox.checked = display.feed.full_content !== false;
            }
        }
        if (baseTableSelect)        baseTableSelect.value        = definition.base_table;
    }

    /** Show whether the row's card is one link; a row of fields has no card. */
    function syncCardLink() {
        if (!cardLinkCheckbox) return;
        cardLinkCheckbox.checked = !!(display.row && display.row.card_link);
        cardLinkCheckbox.disabled = !!(display.row && display.row.fields);
    }

    /**
     * Read the page sizes offered. Text that is no whole number is sent as
     * typed, so the server's refusal names it rather than it being lost.
     */
    function readPageSizes() {
        var sizes = pageSizesInput.value.split(',').map(function (part) {
            return part.trim();
        }).filter(function (part) {
            return part !== '';
        }).map(function (part) {
            return /^\d+$/.test(part) ? parseInt(part, 10) : part;
        });
        var all = !!(pageSizesAllCheckbox && pageSizesAllCheckbox.checked);
        // Null, not left out: a key left out keeps its stored value.
        display.page_sizes = sizes.length || all ? { sizes: sizes, all: all } : null;
        syncToHiddenInputs();
    }

    // -------------------------------------------------------------------------
    // Rendering
    // -------------------------------------------------------------------------

    function renderAllBlocks() {
        // Filters
        filtersContainer.innerHTML = '';
        definition.filters.forEach(function (f, i) {
            filtersContainer.appendChild(createFilterRow(f, i));
        });

        // Sorts
        sortsContainer.innerHTML = '';
        definition.sorts.forEach(function (s, i) {
            sortsContainer.appendChild(createSortRow(s, i));
        });
        refreshListedOptions();

        // Relationships
        relationshipsContainer.innerHTML = '';
        definition.relationships.forEach(function (r, i) {
            relationshipsContainer.appendChild(createRelationshipRow(r, i));
        });

        refreshRelationshipDependents();
        updateRelationshipButton();

        // Includes
        if (includesContainer) {
            includesContainer.innerHTML = '';
            var names = Object.keys(definition.includes || {});
            names.forEach(function (name) {
                includesContainer.appendChild(createIncludeRow(name, definition.includes[name]));
            });
        }
    }

    // -------------------------------------------------------------------------
    // Filter blocks
    // -------------------------------------------------------------------------

    /** `true` when `v` is a JSON object (not null, not an array). */
    function isPlainObject(v) {
        return v !== null && typeof v === 'object' && !Array.isArray(v);
    }

    /**
     * Read a stored `FilterValue` into the shape the value-source UI edits:
     * `{source, text, list, field, arg}`. `source` is one of `fixed`,
     * `current_item`, `current_item_field`, `url_arg`, `current_user`,
     * `current_time`, `current_date`, or `unknown` for an object shape this
     * builder does not recognize (kept verbatim like an unknown operator).
     */
    function parseValueShape(value) {
        if (value === null || value === undefined) {
            return { source: 'fixed', text: '', list: [] };
        }
        if (isRawNumber(value)) {
            return { source: 'fixed', text: value.rawJSON, list: [value.rawJSON] };
        }
        if (typeof value === 'string') {
            if (RESERVED_CONTEXTUAL_KEYWORDS.indexOf(value) !== -1) {
                return { source: value };
            }
            return { source: 'fixed', text: value, list: splitListInput(value) };
        }
        if (Array.isArray(value)) {
            var list = value.map(function (item) {
                if (isRawNumber(item)) return item.rawJSON;
                return typeof item === 'string' ? item : JSON.stringify(item);
            });
            return { source: 'fixed', text: list.join(', '), list: list };
        }
        if (isPlainObject(value)) {
            if (typeof value.url_arg === 'string') return { source: 'url_arg', arg: value.url_arg };
            if (typeof value.current_item_field === 'string') {
                return { source: 'current_item_field', field: value.current_item_field };
            }
            return { source: 'unknown' };
        }
        // A number or boolean: shown as its text form, restored verbatim
        // (its JSON type kept) unless the user edits it.
        return { source: 'fixed', text: String(value), list: [value] };
    }

    /** One value per line, or comma separated (the hint states both). */
    function splitListInput(text) {
        return (text || '')
            .split(/[\n,]+/)
            .map(function (s) { return s.trim(); })
            .filter(function (s) { return s.length > 0; });
    }

    /** Build `<option>`s (grouped by `optgroup`) for one operator `<select>`. */
    function populateOperatorSelect(select, currentValue, unknownOperatorLabel, inCondition, onRelated) {
        select.innerHTML = '';
        if (unknownOperatorLabel !== null) {
            var unknownOpt = document.createElement('option');
            unknownOpt.value = '';
            unknownOpt.textContent = unknownOperatorLabel;
            unknownOpt.selected = true;
            select.appendChild(unknownOpt);
            select.disabled = true;
            return;
        }
        var group = null;
        var groupEl = null;
        OPERATORS.forEach(function (op) {
            if (op.item_only && definition.base_table !== 'item' && op.value !== currentValue) return;
            // "Related rows" operators test a relationship, so they need one, and
            // a relationship's own conditions cannot use them.
            if (EXISTS_OPERATORS[op.value] && op.value !== currentValue
                && (inCondition || !hasExistsRelationship())) return;
            // On a related table the engine reads plain column comparisons only.
            if ((inCondition || onRelated) && !COLUMN_OPERATORS[op.value] && !EXISTS_OPERATORS[op.value]
                && op.value !== currentValue) return;
            if (op.group !== group) {
                group = op.group;
                groupEl = document.createElement('optgroup');
                groupEl.label = group;
                select.appendChild(groupEl);
            }
            var opt = document.createElement('option');
            opt.value = op.value;
            opt.textContent = op.label;
            if (op.value === currentValue) opt.selected = true;
            groupEl.appendChild(opt);
        });
    }

    function createFilterRow(data, index, isNew, opts) {
        opts = opts || {};
        // A condition of a relationship: no "Table" (it reads that relationship),
        // no "Related rows" operators, and its changes are the relationship's.
        var inCondition = !!opts.condition;
        var notify = opts.onChange || function () {
            readFiltersFromDOM();
            syncToHiddenInputs();
        };
        var raw = data;
        // An operator the menu does not list (`custom`, or one newer than
        // this builder) makes the whole filter read only, kept verbatim.
        var unknownOperator = typeof raw.operator !== 'string'
            || (raw.operator !== '' && !OPERATORS.some(function (op) { return op.value === raw.operator; }));
        var parsedValue = parseValueShape(raw.value);
        var unknown = unknownOperator || parsedValue.source === 'unknown';
        var valueTouched = !!isNew;

        var row = document.createElement('div');
        row.className = 'gather-block-row gather-block-row--filter';
        if (unknown) row.className += ' gather-filter-row--unknown';

        var main = document.createElement('div');
        main.className = 'gather-filter-row__main';

        // Field name
        var fieldInput = document.createElement('input');
        fieldInput.type = 'text';
        fieldInput.className = 'form-text';
        fieldInput.placeholder = I18N.strings.field_name;
        fieldInput.value = raw.field || '';
        fieldInput.setAttribute('aria-label', I18N.strings.filter_field_name);
        fieldInput.setAttribute('list', opts.listId || 'gather-item-columns');
        fieldInput.dataset.role = 'field-name';
        fieldInput.disabled = unknown;

        // Operator
        var opSelect = document.createElement('select');
        opSelect.className = 'form-select';
        opSelect.setAttribute('aria-label', I18N.strings.filter_operator);
        var unknownOperatorLabel = unknownOperator
            ? fillTemplate(I18N.strings.unknown_operator_option, {
                operator: typeof raw.operator === 'string'
                    ? raw.operator
                    : (raw.operator && raw.operator.custom ? raw.operator.custom : JSON.stringify(raw.operator)),
            })
            : null;
        function onRelated() {
            return !!tableSelect && tableSelect.desired !== '' && !EXISTS_OPERATORS[opSelect.value];
        }
        populateOperatorSelect(opSelect, unknownOperator ? '' : raw.operator, unknownOperatorLabel, inCondition, onRelated());
        // A row kept verbatim offers no control that would look editable.
        opSelect.disabled = unknown;
        // Returns whether the row is still on the page, so the base table
        // listener drops the refresher of a removed row.
        operatorSelectRefreshers.push(function () {
            if (!row.isConnected) return false;
            if (!unknown) populateOperatorSelect(opSelect, opSelect.value, null, inCondition, onRelated());
            return true;
        });
        // Value source
        var sourceSelect = document.createElement('select');
        sourceSelect.className = 'form-select';
        sourceSelect.setAttribute('aria-label', I18N.strings.value_source);
        [
            ['fixed', I18N.strings.value_source_fixed],
            ['current_item', I18N.strings.value_source_current_item],
            ['current_item_field', I18N.strings.value_source_current_item_field],
            ['url_arg', I18N.strings.value_source_url_arg],
            ['current_user', I18N.strings.value_source_current_user],
            ['current_time', I18N.strings.value_source_current_time],
            ['current_date', I18N.strings.value_source_current_date],
        ].forEach(function (pair) {
            var opt = document.createElement('option');
            opt.value = pair[0];
            opt.textContent = pair[1];
            if (parsedValue.source === pair[0]) opt.selected = true;
            sourceSelect.appendChild(opt);
        });
        sourceSelect.disabled = unknown;

        // Fixed value: single text input
        var fixedInput = document.createElement('input');
        fixedInput.type = 'text';
        fixedInput.className = 'form-text';
        fixedInput.placeholder = I18N.strings.value;
        // A value shape the builder cannot edit is still shown, as JSON.
        fixedInput.value = parsedValue.source === 'unknown' ? JSON.stringify(raw.value) : (parsedValue.text || '');
        fixedInput.setAttribute('aria-label', I18N.strings.filter_value);
        fixedInput.dataset.role = 'value-fixed';
        fixedInput.disabled = unknown;

        // Fixed value: list (in / not_in / has_any_tag / has_all_tags)
        var listInput = document.createElement('textarea');
        listInput.className = 'form-text gather-filter-row__list';
        listInput.setAttribute('aria-label', I18N.strings.filter_value);
        listInput.value = (parsedValue.list || []).join('\n');
        listInput.dataset.role = 'value-list';
        listInput.disabled = unknown;

        // Value source: a field of this item
        var itemFieldInput = document.createElement('input');
        itemFieldInput.type = 'text';
        itemFieldInput.className = 'form-text';
        itemFieldInput.placeholder = I18N.strings.item_field_name_example;
        itemFieldInput.value = parsedValue.field || '';
        itemFieldInput.setAttribute('aria-label', I18N.strings.item_field_name);
        itemFieldInput.dataset.role = 'value-item-field';
        itemFieldInput.disabled = unknown;

        // Value source: a URL argument
        var urlArgInput = document.createElement('input');
        urlArgInput.type = 'text';
        urlArgInput.className = 'form-text';
        urlArgInput.placeholder = I18N.strings.url_arg_name_example;
        urlArgInput.value = parsedValue.arg || '';
        urlArgInput.setAttribute('aria-label', I18N.strings.url_arg_name);
        urlArgInput.dataset.role = 'value-url-arg';
        urlArgInput.disabled = unknown;

        // "Related rows" operators: the field is the relationship tested.
        var existsSelect = null;
        // The relationship (or the base table) the field belongs to. Not in a
        // condition, which always reads its own relationship.
        var tableSelect = null;
        if (!inCondition) {
            existsSelect = document.createElement('select');
            existsSelect.className = 'form-select';
            existsSelect.setAttribute('aria-label', I18N.strings.related_rows_field);
            existsSelect.dataset.role = 'exists-alias';
            existsSelect.disabled = unknown;
            registerAliasSelect(existsSelect, EXISTS_OPERATORS[raw.operator] ? raw.field || '' : '', function () {
                return aliasOptions(topLevelExistsAliases(), false);
            });

            tableSelect = document.createElement('select');
            tableSelect.className = 'form-select';
            tableSelect.setAttribute('aria-label', I18N.strings.filter_table);
            tableSelect.dataset.role = 'table-alias';
            tableSelect.disabled = unknown;
            var loadedAlias = raw.table_alias && raw.table_alias !== definition.base_table ? raw.table_alias : '';
            registerAliasSelect(tableSelect, loadedAlias, function () {
                return aliasOptions(aliasesOfMode('join'), true);
            });
        }

        // Remove button
        var removeBtn = document.createElement('button');
        removeBtn.type = 'button';
        removeBtn.className = 'button button--secondary gather-block-row__remove';
        removeBtn.textContent = I18N.strings.remove;
        removeBtn.setAttribute('aria-label', I18N.strings.remove_filter);

        var hint = document.createElement('p');
        hint.className = 'gather-filter-row__hint description';
        hint.textContent = unknown ? I18N.strings.unknown_filter_note : I18N.strings.fixed_value_hint;

        var error = document.createElement('p');
        error.className = 'gather-filter-row__error';
        error.setAttribute('role', 'alert');
        error.hidden = true;

        /** Show or hide the value controls that match the current operator and source. */
        function updateValueControls() {
            var op = opSelect.value;
            var noValue = NO_VALUE_OPERATORS[op] === true;
            var isList = LIST_OPERATORS[op] === true;
            var source = sourceSelect.value;

            sourceSelect.hidden = noValue;
            fixedInput.hidden = noValue || source !== 'fixed' || isList;
            listInput.hidden = noValue || source !== 'fixed' || !isList;
            itemFieldInput.hidden = noValue || source !== 'current_item_field';
            urlArgInput.hidden = noValue || source !== 'url_arg';
            hint.hidden = unknown ? false : (noValue || source !== 'fixed');
            var testsRelationship = EXISTS_OPERATORS[op] === true;
            fieldInput.hidden = testsRelationship;
            if (existsSelect) existsSelect.hidden = !testsRelationship;
            if (tableSelect) tableSelect.hidden = testsRelationship;
        }
        updateValueControls();

        function markTouched() {
            valueTouched = true;
            error.hidden = true;
            notify();
        }

        fieldInput.addEventListener('input', notify);
        if (existsSelect) existsSelect.addEventListener('change', notify);
        if (tableSelect) {
            tableSelect.addEventListener('change', function () {
                if (unknown) return notify();
                // A related table reads column comparisons only: an operator
                // it cannot use gives way to `equals`.
                var current = opSelect.value;
                var keep = current === '' || COLUMN_OPERATORS[current] || tableSelect.desired === '';
                populateOperatorSelect(opSelect, keep ? current : 'equals', null, inCondition, onRelated());
                if (!keep) opSelect.dispatchEvent(new Event('change'));
                else notify();
            });
        }
        var shownOperator = opSelect.value;
        opSelect.addEventListener('change', function () {
            // Changing the operator alone does not touch the value: a
            // number, boolean or UUID fixed value still keeps its JSON type
            // on save unless the value itself is also edited. Moving between
            // a single value and a list does: the box shown changes, so the
            // value carries over into it and is saved as shown there.
            var wasList = LIST_OPERATORS[shownOperator] === true;
            var isList = LIST_OPERATORS[opSelect.value] === true;
            shownOperator = opSelect.value;
            if (wasList !== isList && sourceSelect.value === 'fixed') {
                if (isList) {
                    listInput.value = splitListInput(fixedInput.value).join('\n');
                } else {
                    fixedInput.value = splitListInput(listInput.value).join(', ');
                }
                valueTouched = true;
            }
            updateValueControls();
            // Nothing chosen yet: start on the first relationship, so the
            // select never shows a blank that saves as an empty field.
            if (existsSelect && EXISTS_OPERATORS[opSelect.value] && existsSelect.desired === '') {
                var first = aliasesOfMode('exists')[0];
                if (first) {
                    existsSelect.desired = first;
                    fillAliasSelect(existsSelect, existsSelect.optionsFn());
                }
            }
            error.hidden = true;
            notify();
        });
        sourceSelect.addEventListener('change', function () {
            updateValueControls();
            markTouched();
        });
        fixedInput.addEventListener('input', markTouched);
        listInput.addEventListener('input', markTouched);
        itemFieldInput.addEventListener('input', markTouched);
        urlArgInput.addEventListener('input', markTouched);
        removeBtn.addEventListener('click', function () {
            row.remove();
            notify();
        });

        /** This row's current value as a `FilterValue` JSON shape. */
        function currentValue() {
            var op = opSelect.value;
            // Untouched under the operator it was loaded with: the stored
            // value as it was, absent when it was absent.
            if (!valueTouched && op === raw.operator) return raw.value;
            if (NO_VALUE_OPERATORS[op]) return null;
            if (!valueTouched) return raw.value !== undefined ? raw.value : null;
            switch (sourceSelect.value) {
                case 'current_item': return 'current_item';
                case 'current_user': return 'current_user';
                case 'current_time': return 'current_time';
                case 'current_date': return 'current_date';
                case 'url_arg': return { url_arg: urlArgInput.value.trim() };
                case 'current_item_field': return { current_item_field: itemFieldInput.value.trim() };
                default:
                    return LIST_OPERATORS[op] ? splitListInput(listInput.value) : fixedInput.value;
            }
        }

        /**
         * `null`, or an error message when a fixed value is written exactly
         * as a reserved contextual keyword (B279): the engine would read it
         * back as that contextual value, never as the literal text.
         */
        function validate() {
            if (unknown) return null;
            var op = opSelect.value;
            // An operator that only works on `item`, left selected after the
            // base table changed.
            var itemOnly = OPERATORS.filter(function (o) { return o.value === op && o.item_only; })[0];
            if (itemOnly && !inCondition && definition.base_table !== 'item') {
                return {
                    message: fillTemplate(I18N.strings.item_only_operator_error, { operator: itemOnly.label }),
                    input: opSelect,
                };
            }
            // An untouched value is saved exactly as it was loaded, never
            // read back from the boxes, so there is nothing to check.
            if (!valueTouched) return null;
            if (NO_VALUE_OPERATORS[op] || sourceSelect.value !== 'fixed') return null;
            // Exactly what is saved: list entries trimmed, a single value as typed.
            var candidates = LIST_OPERATORS[op] ? splitListInput(listInput.value) : [fixedInput.value];
            var hit = candidates.filter(readsAsContextual)[0];
            if (hit === undefined) return null;
            return {
                message: fillTemplate(I18N.strings.reserved_keyword_error, { keyword: hit }),
                input: LIST_OPERATORS[op] ? listInput : fixedInput,
            };
        }

        /**
         * This row's filter: the object it was loaded from, with only the
         * keys this row edits (field, operator, value) replaced. Every other
         * key (`exposed`, `widget`, `table_alias`, anything newer) is kept,
         * so a Save with nothing edited writes the filter back unchanged.
         */
        function readFilter() {
            if (unknown) return raw;
            var filter = Object.assign({}, raw);
            filter.operator = opSelect.value;
            filter.field = EXISTS_OPERATORS[filter.operator] && existsSelect
                ? existsSelect.value
                : fieldInput.value.trim();
            if (EXISTS_OPERATORS[filter.operator] && raw.operator !== filter.operator) {
                // Switched to a test of a relationship, which reads no table
                // of its own. A stored one is written back as it was.
                delete filter.table_alias;
            } else if (EXISTS_OPERATORS[filter.operator]) {
                // untouched
            } else if (tableSelect) {
                writeAliasKey(filter, raw, 'table_alias', tableSelect.desired);
            }
            var value = currentValue();
            if (value === undefined) {
                delete filter.value;
            } else {
                filter.value = value;
            }
            return filter;
        }

        row.readFilter = readFilter;
        row.validateFilter = function () {
            var problem = validate();
            if (problem) {
                error.textContent = problem.message;
                error.hidden = false;
            }
            return problem;
        };

        main.appendChild(fieldInput);
        main.appendChild(opSelect);
        main.appendChild(sourceSelect);
        main.appendChild(fixedInput);
        main.appendChild(listInput);
        main.appendChild(itemFieldInput);
        main.appendChild(urlArgInput);
        if (existsSelect) main.appendChild(existsSelect);
        if (tableSelect) main.appendChild(tableSelect);
        main.appendChild(removeBtn);

        row.appendChild(main);
        row.appendChild(hint);
        row.appendChild(error);

        return row;
    }

    function readFiltersFromDOM() {
        var rows = filtersContainer.querySelectorAll('.gather-block-row--filter');
        definition.filters = [];
        rows.forEach(function (row) {
            definition.filters.push(row.readFilter());
        });
    }

    /**
     * `null`, or the first filter row's validation problem: a fixed value
     * written exactly as a reserved contextual keyword (B279).
     */
    function validateFiltersInDOM() {
        var rows = Array.prototype.slice.call(filtersContainer.querySelectorAll('.gather-block-row--filter'))
            .concat(Array.prototype.slice.call(relationshipsContainer.querySelectorAll('.gather-block-row--filter')));
        for (var i = 0; i < rows.length; i++) {
            var problem = rows[i].validateFilter();
            if (problem) return problem;
        }
        return null;
    }

    // -------------------------------------------------------------------------
    // Sort blocks
    // -------------------------------------------------------------------------

    function createSortRow(data, index) {
        var row = document.createElement('div');
        row.className = 'gather-block-row gather-block-row--sort';
        // The sort as loaded: keys this row does not edit (`table_alias`,
        // anything newer) are written back as they were.
        row.loaded = data || {};

        // Field name
        var fieldInput = document.createElement('input');
        fieldInput.type = 'text';
        fieldInput.className = 'form-text';
        fieldInput.placeholder = I18N.strings.field_name;
        fieldInput.value = data.field || '';
        fieldInput.setAttribute('aria-label', I18N.strings.sort_field_name);
        fieldInput.setAttribute('list', 'gather-item-columns');
        fieldInput.dataset.role = 'field-name';

        // Direction
        var dirSelect = document.createElement('select');
        dirSelect.className = 'form-select';
        dirSelect.setAttribute('aria-label', I18N.strings.sort_direction);
        dirSelect.dataset.role = 'sort-direction';
        SORT_DIRECTIONS.forEach(function (d) {
            var opt = document.createElement('option');
            opt.value = d.value;
            opt.textContent = d.label;
            if (data.direction === d.value && !data.as_listed) opt.selected = true;
            dirSelect.appendChild(opt);
        });
        // "In the order listed" (B540): offered on an `id` sort while the
        // gather filters on id with "in", the list the order is read from.
        var listedOpt = document.createElement('option');
        listedOpt.value = LISTED;
        listedOpt.textContent = I18N.strings.sort_as_listed;
        if (data.as_listed) listedOpt.selected = true;
        dirSelect.appendChild(listedOpt);
        row.listedOpt = listedOpt;

        // The base table, or the joined relationship, the field belongs to.
        var tableSelect = document.createElement('select');
        tableSelect.className = 'form-select';
        tableSelect.setAttribute('aria-label', I18N.strings.sort_table);
        tableSelect.dataset.role = 'table-alias';
        var loadedAlias = row.loaded.table_alias && row.loaded.table_alias !== definition.base_table
            ? row.loaded.table_alias : '';
        registerAliasSelect(tableSelect, loadedAlias, function () {
            return aliasOptions(aliasesOfMode('join'), true);
        });
        row.tableSelect = tableSelect;

        // Remove button
        var removeBtn = document.createElement('button');
        removeBtn.type = 'button';
        removeBtn.className = 'button button--secondary gather-block-row__remove';
        removeBtn.textContent = I18N.strings.remove;
        removeBtn.setAttribute('aria-label', I18N.strings.remove_sort);

        // Events
        fieldInput.addEventListener('input', function () {
            readSortsFromDOM();
            syncToHiddenInputs();
        });
        tableSelect.addEventListener('change', function () {
            readSortsFromDOM();
            syncToHiddenInputs();
        });
        dirSelect.addEventListener('change', function () {
            readSortsFromDOM();
            syncToHiddenInputs();
        });
        removeBtn.addEventListener('click', function () {
            row.remove();
            readSortsFromDOM();
            syncToHiddenInputs();
        });

        row.appendChild(fieldInput);
        row.appendChild(dirSelect);
        row.appendChild(tableSelect);
        row.appendChild(removeBtn);

        return row;
    }

    function readSortsFromDOM() {
        var rows = sortsContainer.querySelectorAll('.gather-block-row--sort');
        definition.sorts = [];
        rows.forEach(function (row) {
            var sort = Object.assign({}, row.loaded);
            sort.field     = row.querySelector('[data-role="field-name"]').value.trim();
            var direction  = row.querySelector('[data-role="sort-direction"]').value;
            if (direction === LISTED) {
                sort.direction = 'asc';
                sort.as_listed = true;
            } else {
                sort.direction = direction;
                delete sort.as_listed;
            }
            writeAliasKey(sort, row.loaded, 'table_alias', row.tableSelect.desired);
            definition.sorts.push(sort);
        });
        refreshListedOptions();
    }

    /** Whether the gather filters on `id` with "in": what "In the order listed" reads. */
    function hasListedIds() {
        return (definition.filters || []).some(function (f) {
            return f.field === 'id' && f.operator === 'in' && !f.table_alias;
        });
    }

    /**
     * Show "In the order listed" on each sort row it applies to (an `id`
     * sort, with an id "in" filter), and hide it elsewhere. A row already
     * set to it keeps it visible, so the save can say what is missing.
     */
    function refreshListedOptions() {
        if (!sortsContainer) return;
        var applies = hasListedIds();
        sortsContainer.querySelectorAll('.gather-block-row--sort').forEach(function (row) {
            if (!row.listedOpt) return;
            var field = row.querySelector('[data-role="field-name"]').value.trim();
            var show = (applies && field === 'id') || row.listedOpt.selected;
            row.listedOpt.hidden = !show;
            row.listedOpt.disabled = !show;
        });
    }

    // -------------------------------------------------------------------------
    // Relationship blocks
    // -------------------------------------------------------------------------

    function createRelationshipRow(data, index) {
        var row = document.createElement('div');
        row.className = 'gather-block-row gather-block-row--relationship';
        // The relationship as loaded: keys this row does not edit (anything
        // newer than this builder) are written back as they were.
        row.loaded = data || {};
        data = row.loaded;
        columnListCounter += 1;
        var columnListId = 'gather-columns-' + columnListCounter;

        var main = document.createElement('div');
        main.className = 'gather-relationship-row__main';

        // Name (used as table alias in joins)
        var nameInput = document.createElement('input');
        nameInput.type = 'text';
        nameInput.className = 'form-text';
        nameInput.placeholder = I18N.strings.name_alias;
        nameInput.value = data.name || '';
        nameInput.setAttribute('aria-label', I18N.strings.relationship_name);
        nameInput.dataset.role = 'rel-name';
        var knownName = nameInput.value;

        // Kind: a join, or "only when a matching row exists"
        var modeSelect = document.createElement('select');
        modeSelect.className = 'form-select';
        modeSelect.setAttribute('aria-label', I18N.strings.relationship_mode);
        modeSelect.dataset.role = 'rel-mode';
        [['join', I18N.strings.mode_join], ['exists', I18N.strings.mode_exists]].forEach(function (pair) {
            var opt = document.createElement('option');
            opt.value = pair[0];
            opt.textContent = pair[1];
            modeSelect.appendChild(opt);
        });
        modeSelect.value = modeOf(data);

        // Join type
        var joinSelect = document.createElement('select');
        joinSelect.className = 'form-select';
        joinSelect.setAttribute('aria-label', I18N.strings.join_type);
        joinSelect.dataset.role = 'rel-join-type';
        JOIN_TYPES.forEach(function (jt) {
            var opt = document.createElement('option');
            opt.value = jt.value;
            opt.textContent = jt.label;
            if (data.join_type === jt.value) opt.selected = true;
            joinSelect.appendChild(opt);
        });

        // Target table: the registered joinable tables, or typed text
        var tableSelect = null;
        var targetInput = document.createElement('input');
        targetInput.type = 'text';
        targetInput.className = 'form-text';
        targetInput.placeholder = I18N.strings.target_table;
        targetInput.value = data.target_table || '';
        targetInput.setAttribute('aria-label', I18N.strings.other_table_name);
        targetInput.dataset.role = 'rel-target-text';
        if (TABLES.length > 0) {
            tableSelect = document.createElement('select');
            tableSelect.className = 'form-select';
            tableSelect.setAttribute('aria-label', I18N.strings.target_table);
            tableSelect.dataset.role = 'rel-target';
            TABLES.forEach(function (t) {
                var opt = document.createElement('option');
                opt.value = t.table;
                opt.textContent = t.table;
                tableSelect.appendChild(opt);
            });
            var other = document.createElement('option');
            other.value = '';
            other.textContent = I18N.strings.other_table;
            tableSelect.appendChild(other);
            tableSelect.value = TABLES.some(function (t) { return t.table === data.target_table; })
                ? data.target_table : '';
        }
        function targetValue() {
            return tableSelect && tableSelect.value !== '' ? tableSelect.value : targetInput.value.trim();
        }

        // The columns the target table allows, offered to the field boxes
        var columnList = document.createElement('datalist');
        columnList.id = columnListId;
        function refreshColumns() {
            targetInput.hidden = tableSelect !== null && tableSelect.value !== '';
            columnList.innerHTML = '';
            var table = TABLES.filter(function (t) { return t.table === targetValue(); })[0];
            ((table && table.columns) || []).forEach(function (c) {
                var opt = document.createElement('option');
                opt.value = c;
                columnList.appendChild(opt);
            });
        }

        // Joins from: the base table, or the relationship the local field belongs to
        var localSelect = document.createElement('select');
        localSelect.className = 'form-select';
        localSelect.setAttribute('aria-label', I18N.strings.joins_from);
        localSelect.dataset.role = 'rel-local-table';
        var nestingBlocked = false;
        function relationshipNamed(name) {
            return definition.relationships.filter(function (r) { return r.name === name; })[0];
        }
        /** How many semi joins deep `name` already sits; `-1` when `self` is in its chain. */
        function existsDepthOf(name, self) {
            var depth = 0;
            var at = name;
            var steps = 0;
            while (at && steps < 20) {
                if (at === self) return -1;
                var rel = relationshipNamed(at);
                if (!rel || modeOf(rel) !== 'exists') break;
                depth += 1;
                at = rel.local_table;
                steps += 1;
            }
            return depth;
        }
        /** How many exists relationships are chained below `name`. */
        function existsHeightBelow(name, guard) {
            if (!name || guard > 20) return 0;
            var height = 0;
            definition.relationships.forEach(function (r) {
                if (modeOf(r) === 'exists' && r.local_table === name) {
                    height = Math.max(height, 1 + existsHeightBelow(r.name, guard + 1));
                }
            });
            return height;
        }
        function ownIndex() {
            var rows = Array.prototype.slice.call(relationshipsContainer.children);
            var at = rows.indexOf(row);
            return at === -1 ? index : at;
        }
        function localOptions() {
            var self = nameInput.value.trim();
            var mine = ownIndex();
            nestingBlocked = false;
            var options = [{ value: '', label: definition.base_table }];
            definition.relationships.forEach(function (rel, at) {
                if (!rel.name || rel.name === self) return;
                var blocked;
                if (modeSelect.value === 'join') {
                    // A join starts from the base table or an earlier join.
                    blocked = modeOf(rel) !== 'join' || at >= mine;
                } else {
                    var depth = existsDepthOf(rel.name, self);
                    // This row and the exists relationships below it move with it.
                    var total = depth + 1 + existsHeightBelow(self, 0);
                    blocked = depth === -1 || total > MAX_EXISTS_NESTING;
                    if (depth !== -1 && total > MAX_EXISTS_NESTING) nestingBlocked = true;
                }
                options.push({ value: rel.name, label: rel.name, disabled: blocked });
            });
            return options;
        }
        registerAliasSelect(
            localSelect,
            data.local_table && data.local_table !== definition.base_table ? data.local_table : '',
            localOptions
        );

        // Local field
        var localInput = document.createElement('input');
        localInput.type = 'text';
        localInput.className = 'form-text';
        localInput.placeholder = I18N.strings.local_field;
        localInput.value = data.local_field || '';
        localInput.setAttribute('aria-label', I18N.strings.local_field);
        localInput.dataset.role = 'rel-local-field';

        // Foreign field
        var foreignInput = document.createElement('input');
        foreignInput.type = 'text';
        foreignInput.className = 'form-text';
        foreignInput.placeholder = I18N.strings.foreign_field;
        foreignInput.value = data.foreign_field || '';
        foreignInput.setAttribute('aria-label', I18N.strings.foreign_field);
        foreignInput.setAttribute('list', columnListId);
        foreignInput.dataset.role = 'rel-foreign-field';

        // Remove button
        var removeBtn = document.createElement('button');
        removeBtn.type = 'button';
        removeBtn.className = 'button button--secondary gather-block-row__remove';
        removeBtn.textContent = I18N.strings.remove;
        removeBtn.setAttribute('aria-label', I18N.strings.remove_relationship);

        // Conditions: filters on the related table, read against this alias
        var conditionsBox = document.createElement('div');
        conditionsBox.className = 'gather-relationship-row__conditions';
        var conditionsHeading = document.createElement('p');
        conditionsHeading.className = 'gather-relationship-row__heading';
        conditionsHeading.textContent = I18N.strings.conditions_heading;
        var conditionsList = document.createElement('div');
        conditionsList.className = 'gather-relationship-row__conditions-list';
        conditionsList.setAttribute('role', 'group');
        conditionsList.setAttribute('aria-label', I18N.strings.conditions_heading);
        var addConditionBtn = document.createElement('button');
        addConditionBtn.type = 'button';
        addConditionBtn.className = 'button button--secondary';
        addConditionBtn.textContent = I18N.strings.add_condition;
        addConditionBtn.dataset.role = 'add-condition';

        var hint = document.createElement('p');
        hint.className = 'gather-relationship-row__hint description';
        hint.hidden = true;

        // The server's own message for this relationship, beside it.
        var errors = document.createElement('div');
        errors.className = 'gather-relationship-row__errors';
        SERVER_ERRORS.forEach(function (message) {
            var named = /[Rr]elationship '([^']+)'/.exec(message);
            if (!named || !knownName || named[1] !== knownName) return;
            var p = document.createElement('p');
            p.className = 'gather-filter-row__error';
            p.setAttribute('role', 'alert');
            p.textContent = message;
            errors.appendChild(p);
        });

        // A change that can alter which relationships exist, their names, modes
        // or parents: every control that names one is refreshed and re-read.
        function changed() {
            readRelationshipsFromDOM();
            refreshRelationshipDependents();
            readFiltersFromDOM();
            readSortsFromDOM();
            syncToHiddenInputs();
            updateRelationshipButton();
        }

        // A change to a column name or a condition: no other control's
        // choices depend on it, so only the definition is re-read.
        function valueChanged() {
            readRelationshipsFromDOM();
            syncToHiddenInputs();
        }

        function addConditionRow(condition, isNew) {
            conditionsList.appendChild(createFilterRow(condition, 0, isNew, {
                condition: true,
                listId: columnListId,
                onChange: valueChanged,
            }));
        }
        (Array.isArray(data.conditions) ? data.conditions : []).forEach(function (c) {
            addConditionRow(c, false);
        });
        addConditionBtn.addEventListener('click', function () {
            addConditionRow({ field: '', operator: 'equals', value: '' }, true);
            valueChanged();
        });

        /** Turn an option off when its limit is reached, and say why. */
        row.refreshLimits = function () {
            var others = Array.prototype.filter.call(
                relationshipsContainer.querySelectorAll('.gather-block-row--relationship'),
                function (r) { return r !== row; }
            );
            var joins = others.filter(function (r) { return r.currentMode() === 'join'; }).length;
            var exists = others.length - joins;
            modeSelect.options[0].disabled = joins >= MAX_JOINS && modeSelect.value !== 'join';
            modeSelect.options[1].disabled = exists >= MAX_EXISTS && modeSelect.value !== 'exists';
            var blocked = [];
            if (modeSelect.options[0].disabled) blocked.push(fillTemplate(I18N.strings.max_joins_reached, { max: MAX_JOINS }));
            if (modeSelect.options[1].disabled) blocked.push(fillTemplate(I18N.strings.max_exists_reached, { max: MAX_EXISTS }));
            if (nestingBlocked) blocked.push(fillTemplate(I18N.strings.exists_nesting_limit, { max: MAX_EXISTS_NESTING }));
            hint.textContent = blocked.join(' ');
            hint.hidden = blocked.length === 0;
        };
        row.currentMode = function () { return modeSelect.value; };
        row.readRelationship = function () {
            var rel = Object.assign({}, row.loaded);
            rel.name = nameInput.value.trim();
            rel.join_type = joinSelect.value;
            rel.target_table = targetValue();
            rel.local_field = localInput.value.trim();
            rel.foreign_field = foreignInput.value.trim();
            if (modeSelect.value === 'join' && row.loaded.mode === undefined) {
                delete rel.mode;
            } else {
                rel.mode = modeSelect.value;
            }
            writeAliasKey(rel, row.loaded, 'local_table', localSelect.desired);
            var conditions = Array.prototype.map.call(
                conditionsList.querySelectorAll('.gather-block-row--filter'),
                function (c) { return c.readFilter(); }
            );
            if (conditions.length > 0) {
                rel.conditions = conditions;
            } else {
                delete rel.conditions;
            }
            return rel;
        };

        nameInput.addEventListener('input', function () {
            renameAlias(knownName, nameInput.value.trim());
            knownName = nameInput.value.trim();
            changed();
        });
        modeSelect.addEventListener('change', changed);
        joinSelect.addEventListener('change', changed);
        if (tableSelect) {
            tableSelect.addEventListener('change', function () {
                refreshColumns();
                changed();
            });
        }
        targetInput.addEventListener('input', function () {
            refreshColumns();
            changed();
        });
        localSelect.addEventListener('change', changed);
        localInput.addEventListener('input', valueChanged);
        foreignInput.addEventListener('input', valueChanged);
        removeBtn.addEventListener('click', function () {
            row.remove();
            changed();
        });

        main.appendChild(nameInput);
        main.appendChild(modeSelect);
        main.appendChild(joinSelect);
        if (tableSelect) main.appendChild(tableSelect);
        main.appendChild(targetInput);
        main.appendChild(localSelect);
        main.appendChild(localInput);
        main.appendChild(foreignInput);
        main.appendChild(removeBtn);
        conditionsBox.appendChild(conditionsHeading);
        conditionsBox.appendChild(conditionsList);
        conditionsBox.appendChild(addConditionBtn);
        row.appendChild(main);
        row.appendChild(columnList);
        row.appendChild(hint);
        row.appendChild(errors);
        row.appendChild(conditionsBox);
        refreshColumns();

        return row;
    }

    var columnListCounter = 0;

    function readRelationshipsFromDOM() {
        var rows = relationshipsContainer.querySelectorAll('.gather-block-row--relationship');
        definition.relationships = [];
        rows.forEach(function (row) {
            definition.relationships.push(row.readRelationship());
        });
    }

    function updateRelationshipButton() {
        if (!addRelationshipBtn) return;
        var rows = relationshipsContainer.querySelectorAll('.gather-block-row--relationship');
        Array.prototype.forEach.call(rows, function (r) { r.refreshLimits(); });
        var joins = Array.prototype.filter.call(rows, function (r) { return r.currentMode() === 'join'; }).length;
        var exists = rows.length - joins;
        var hintId = 'relationship-limit-hint';
        var hint = document.getElementById(hintId);
        if (!hint) {
            hint = document.createElement('p');
            hint.id = hintId;
            hint.className = 'description';
            hint.setAttribute('role', 'status');
            addRelationshipBtn.parentNode.appendChild(hint);
        }
        if (joins >= MAX_JOINS && exists >= MAX_EXISTS) {
            addRelationshipBtn.disabled = true;
            addRelationshipBtn.setAttribute('aria-describedby', hintId);
            hint.textContent = fillTemplate(I18N.strings.max_relationships_reached, { max: MAX_JOINS + MAX_EXISTS });
            hint.hidden = false;
        } else {
            addRelationshipBtn.disabled = false;
            addRelationshipBtn.removeAttribute('aria-describedby');
            hint.textContent = '';
            hint.hidden = true;
        }
        addRelationshipBtn.title = hint.textContent;
    }

    // -------------------------------------------------------------------------
    // Include blocks (Story 23.10)
    // -------------------------------------------------------------------------

    function createIncludeRow(name, data) {
        var row = document.createElement('div');
        row.className = 'gather-block-row gather-block-row--include';
        // The include as loaded: its child definition's filters and sorts,
        // and any other key this row does not edit, are written back as
        // they were.
        row.loaded = data || {};
        row.style.cssText = 'border: 1px solid var(--gray-300, #ccc); padding: 0.75rem; border-radius: 0.25rem; margin-bottom: 0.5rem;';

        // Name
        var nameInput = document.createElement('input');
        nameInput.type = 'text';
        nameInput.className = 'form-text';
        nameInput.placeholder = I18N.strings.include_name;
        nameInput.value = name || '';
        nameInput.setAttribute('aria-label', I18N.strings.include_name);
        nameInput.dataset.role = 'include-name';

        // Parent field
        var parentInput = document.createElement('input');
        parentInput.type = 'text';
        parentInput.className = 'form-text';
        parentInput.placeholder = I18N.strings.parent_field_example;
        parentInput.value = data.parent_field || '';
        parentInput.setAttribute('aria-label', I18N.strings.parent_field);
        parentInput.dataset.role = 'parent-field';

        // Child field
        var childInput = document.createElement('input');
        childInput.type = 'text';
        childInput.className = 'form-text';
        childInput.placeholder = I18N.strings.child_field_example;
        childInput.value = data.child_field || '';
        childInput.setAttribute('aria-label', I18N.strings.child_field);
        childInput.dataset.role = 'child-field';

        // Child base table
        var childTableInput = document.createElement('input');
        childTableInput.type = 'text';
        childTableInput.className = 'form-text';
        childTableInput.placeholder = I18N.strings.child_base_table;
        childTableInput.value = (data.definition && data.definition.base_table) || 'item';
        childTableInput.setAttribute('aria-label', I18N.strings.child_base_table);
        childTableInput.dataset.role = 'child-table';

        // Child item type
        var childTypeInput = document.createElement('input');
        childTypeInput.type = 'text';
        childTypeInput.className = 'form-text';
        childTypeInput.placeholder = I18N.strings.child_item_type_optional;
        childTypeInput.value = (data.definition && data.definition.item_type) || '';
        childTypeInput.setAttribute('aria-label', I18N.strings.child_item_type);
        childTypeInput.dataset.role = 'child-type';

        // Singular checkbox
        var singularLabel = document.createElement('label');
        singularLabel.style.cssText = 'display: inline-flex; align-items: center; gap: 0.25rem;';
        var singularCheckbox = document.createElement('input');
        singularCheckbox.type = 'checkbox';
        singularCheckbox.checked = data.singular || false;
        singularCheckbox.dataset.role = 'singular';
        singularLabel.appendChild(singularCheckbox);
        singularLabel.appendChild(document.createTextNode(' ' + I18N.strings.singular_label));

        // Limit
        var limitInput = document.createElement('input');
        limitInput.type = 'number';
        limitInput.className = 'form-text';
        limitInput.placeholder = I18N.strings.limit;
        limitInput.value = (data.display && data.display.items_per_page) || '';
        limitInput.setAttribute('aria-label', I18N.strings.include_limit);
        limitInput.dataset.role = 'include-limit';
        limitInput.style.width = '120px';

        // Remove button
        var removeBtn = document.createElement('button');
        removeBtn.type = 'button';
        removeBtn.className = 'button button--secondary gather-block-row__remove';
        removeBtn.textContent = I18N.strings.remove;
        removeBtn.setAttribute('aria-label', I18N.strings.remove_include);

        // Events
        function onChange() {
            readIncludesFromDOM();
            syncToHiddenInputs();
        }

        nameInput.addEventListener('input', onChange);
        parentInput.addEventListener('input', onChange);
        childInput.addEventListener('input', onChange);
        childTableInput.addEventListener('input', onChange);
        childTypeInput.addEventListener('input', onChange);
        singularCheckbox.addEventListener('change', onChange);
        limitInput.addEventListener('input', onChange);
        removeBtn.addEventListener('click', function () {
            row.remove();
            readIncludesFromDOM();
            syncToHiddenInputs();
        });

        // Layout
        var grid = document.createElement('div');
        grid.style.cssText = 'display: grid; grid-template-columns: 1fr 1fr; gap: 0.5rem; margin-bottom: 0.5rem;';
        grid.appendChild(nameInput);
        grid.appendChild(childTableInput);
        grid.appendChild(parentInput);
        grid.appendChild(childInput);
        grid.appendChild(childTypeInput);
        grid.appendChild(limitInput);

        row.appendChild(grid);
        row.appendChild(singularLabel);
        row.appendChild(removeBtn);

        return row;
    }

    function readIncludesFromDOM() {
        if (!includesContainer) return;
        var rows = includesContainer.querySelectorAll('.gather-block-row--include');
        definition.includes = {};
        rows.forEach(function (row) {
            var name = row.querySelector('[data-role="include-name"]').value.trim();
            if (!name) return;

            var parentField = row.querySelector('[data-role="parent-field"]').value.trim();
            var childField = row.querySelector('[data-role="child-field"]').value.trim();
            var childTable = row.querySelector('[data-role="child-table"]').value.trim() || 'item';
            var childType = row.querySelector('[data-role="child-type"]').value.trim();
            var singular = row.querySelector('[data-role="singular"]').checked;
            var limitVal = parseInt(row.querySelector('[data-role="include-limit"]').value, 10);

            var loaded = row.loaded;
            var childDef = Object.assign({}, loaded.definition || {});
            childDef.base_table = childTable;
            if (childType) {
                childDef.item_type = childType;
            } else {
                delete childDef.item_type;
            }

            var include = Object.assign({}, loaded);
            include.definition = childDef;
            include.parent_field = parentField;
            include.child_field = childField;
            if (singular || Object.prototype.hasOwnProperty.call(loaded, 'singular')) {
                include.singular = singular;
            }

            var loadedLimit = loaded.display ? loaded.display.items_per_page : undefined;
            var limit = !isNaN(limitVal) && limitVal > 0 ? limitVal : undefined;
            if (limit !== loadedLimit) {
                var includeDisplay = Object.assign({}, loaded.display || {});
                if (limit === undefined) {
                    delete includeDisplay.items_per_page;
                } else {
                    includeDisplay.items_per_page = limit;
                }
                if (Object.keys(includeDisplay).length) {
                    include.display = includeDisplay;
                } else {
                    delete include.display;
                }
            }

            definition.includes[name] = include;
        });
    }

    // -------------------------------------------------------------------------
    // Add buttons
    // -------------------------------------------------------------------------

    function bindAddButtons() {
        if (addFilterBtn) {
            addFilterBtn.addEventListener('click', function () {
                var newFilter = { field: '', operator: 'equals', value: '' };
                definition.filters.push(newFilter);
                filtersContainer.appendChild(createFilterRow(newFilter, definition.filters.length - 1, true));
                syncToHiddenInputs();
            });
        }

        if (addSortBtn) {
            addSortBtn.addEventListener('click', function () {
                var newSort = { field: '', direction: 'asc' };
                definition.sorts.push(newSort);
                sortsContainer.appendChild(createSortRow(newSort, definition.sorts.length - 1));
                syncToHiddenInputs();
            });
        }

        if (addRelationshipBtn) {
            addRelationshipBtn.addEventListener('click', function () {
                var rows = relationshipsContainer.querySelectorAll('.gather-block-row--relationship');
                var joins = Array.prototype.filter.call(rows, function (r) { return r.currentMode() === 'join'; }).length;
                if (joins >= MAX_JOINS && rows.length - joins >= MAX_EXISTS) return;
                var newRel = { name: '', join_type: 'inner', target_table: '', local_field: '', foreign_field: '' };
                // Joins first; "only when a matching row exists" once they are used.
                if (joins >= MAX_JOINS) newRel.mode = 'exists';
                definition.relationships.push(newRel);
                relationshipsContainer.appendChild(createRelationshipRow(newRel, definition.relationships.length - 1));
                readRelationshipsFromDOM();
                refreshRelationshipDependents();
                syncToHiddenInputs();
                updateRelationshipButton();
            });
        }

        if (addIncludeBtn) {
            addIncludeBtn.addEventListener('click', function () {
                var newInclude = {
                    definition: { base_table: 'item' },
                    parent_field: 'id',
                    child_field: '',
                    singular: false
                };
                var name = 'include_' + Date.now();
                definition.includes[name] = newInclude;
                if (includesContainer) {
                    includesContainer.appendChild(createIncludeRow(name, newInclude));
                }
                syncToHiddenInputs();
            });
        }
    }

    // -------------------------------------------------------------------------
    // Display config sync
    // -------------------------------------------------------------------------

    function bindDisplayListeners() {
        if (displaySpreadSelect) {
            displaySpreadSelect.addEventListener('change', function () {
                var name = displaySpreadSelect.value;
                // The settings are the posted settings form's; the server
                // checks them against the spread's schema and writes the
                // matching format beside the spread.
                display.spread = { name: name, settings: {} };
                display.format = FORMAT_OF_SPREAD[name] || 'list';
                showSpreadSettings();
                syncToHiddenInputs();
            });
        }
        // Editing a spread's settings chooses that spread: its settings are
        // saved only with it.
        document.querySelectorAll('[data-spread-settings]').forEach(function (box) {
            var choose = function () {
                if (display.spread || !displaySpreadSelect) return;
                var name = displaySpreadSelect.value;
                display.spread = { name: name, settings: {} };
                display.format = FORMAT_OF_SPREAD[name] || 'list';
                syncToHiddenInputs();
            };
            box.addEventListener('input', choose);
            box.addEventListener('change', choose);
        });
        if (displayRowSelect) {
            displayRowSelect.addEventListener('change', function () {
                var value = displayRowSelect.value;
                if (value === 'fields') {
                    display.row = { fields: definition.fields.map(function (f) {
                        // The row key the gather gives the field
                        // (QueryField::result_key).
                        var key = f.field_name.indexOf('fields.') === 0
                            ? (f.label || f.field_name.slice(7))
                            : f.field_name;
                        return { field: key, label: f.label || null };
                    }) };
                } else if (value.indexOf('lens:') === 0) {
                    display.row = {
                        lens: value.slice(5),
                        card_link: !!(display.row && display.row.card_link)
                    };
                } else {
                    display.row = null;
                }
                syncCardLink();
                syncToHiddenInputs();
            });
        }

        if (cardLinkCheckbox) {
            cardLinkCheckbox.addEventListener('change', function () {
                // A stored row names its lens: the card, when none was chosen.
                if (!display.row) display.row = { lens: 'card' };
                display.row.card_link = cardLinkCheckbox.checked;
                if (displayRowSelect) displayRowSelect.value = 'lens:' + display.row.lens;
                syncToHiddenInputs();
            });
        }

        if (noMatchesTextInput) {
            noMatchesTextInput.addEventListener('input', function () {
                display.no_matches_text = noMatchesTextInput.value || null;
                syncToHiddenInputs();
            });
        }

        if (pageSizesInput) pageSizesInput.addEventListener('input', readPageSizes);
        if (pageSizesAllCheckbox) pageSizesAllCheckbox.addEventListener('change', readPageSizes);

        if (itemsPerPageInput) {
            itemsPerPageInput.addEventListener('input', function () {
                var val = parseInt(itemsPerPageInput.value, 10);
                // Blank: the site's items per page (/admin/config/site).
                display.items_per_page = (!isNaN(val) && val > 0) ? val : null;
                syncToHiddenInputs();
            });
        }

        if (emptyTextInput) {
            emptyTextInput.addEventListener('input', function () {
                display.empty_text = emptyTextInput.value;
                syncToHiddenInputs();
            });
        }

        if (canonicalUrlInput) {
            canonicalUrlInput.addEventListener('input', function () {
                display.canonical_url = canonicalUrlInput.value;
                syncToHiddenInputs();
            });
        }

        if (pagerEnabledCheckbox) {
            pagerEnabledCheckbox.addEventListener('change', function () {
                display.pager.enabled = pagerEnabledCheckbox.checked;
                syncToHiddenInputs();
            });
        }

        if (pagerShowCountCheckbox) {
            pagerShowCountCheckbox.addEventListener('change', function () {
                display.pager.show_count = pagerShowCountCheckbox.checked;
                syncToHiddenInputs();
            });
        }

        if (pagerZeroBasedCheckbox) {
            pagerZeroBasedCheckbox.addEventListener('change', function () {
                display.pager.zero_based = pagerZeroBasedCheckbox.checked;
                syncToHiddenInputs();
            });
        }

        if (feedItemsInput) {
            feedItemsInput.addEventListener('input', function () {
                var val = parseInt(feedItemsInput.value, 10);
                if (display.feed && !isNaN(val) && val > 0) {
                    display.feed.items = val;
                    syncToHiddenInputs();
                }
            });
        }

        if (feedFullContentCheckbox) {
            feedFullContentCheckbox.addEventListener('change', function () {
                if (display.feed) {
                    display.feed.full_content = feedFullContentCheckbox.checked;
                    syncToHiddenInputs();
                }
            });
        }
    }

    // -------------------------------------------------------------------------
    // Base table sync
    // -------------------------------------------------------------------------

    function bindBaseTableListener() {
        if (!baseTableSelect) return;

        baseTableSelect.addEventListener('change', function () {
            definition.base_table = baseTableSelect.value;
            definition.stage_aware = !!STAGE_AWARE_TABLES[definition.base_table];
            // `semantic_similarity` only applies to `item`: drop it from (or
            // restore it to) every filter row's operator list.
            refreshRelationshipDependents();
            readFiltersFromDOM();
            syncToHiddenInputs();
        });
    }

    // -------------------------------------------------------------------------
    // Serialization
    // -------------------------------------------------------------------------

    // The spread a format is read as, and the format written beside a spread
    // for the release before spreads (docs/design/display.md, section 4).
    var SPREAD_OF_FORMAT = { table: 'table', list: 'list', grid: 'grid', unformatted: 'list' };
    var FORMAT_OF_SPREAD = { table: 'table', list: 'list', grid: 'grid' };

    /**
     * Show the chosen spread's settings form (generated on the server from
     * its settings schema) and hide the others'.
     */
    function showSpreadSettings() {
        var name = displaySpreadSelect ? displaySpreadSelect.value : '';
        document.querySelectorAll('[data-spread-settings]').forEach(function (box) {
            box.hidden = box.getAttribute('data-spread-settings') !== name;
        });
    }

    function syncToHiddenInputs() {
        definitionInput.value = JSON.stringify(definition);
        refreshListedOptions();
        displayInput.value = JSON.stringify(display);
    }

    // -------------------------------------------------------------------------
    // Live preview (Story 23.3)
    // -------------------------------------------------------------------------

    function bindPreviewButton() {
        if (!previewBtn) return;

        previewBtn.addEventListener('click', function () {
            loadPreview();
        });
    }

    function loadPreview() {
        // Ensure latest state is serialized
        syncToHiddenInputs();

        // Disable button during request
        previewBtn.disabled = true;
        previewBtn.textContent = I18N.strings.loading;

        // Clear previous results
        previewResults.innerHTML = '';
        var loadingMsg = document.createElement('p');
        loadingMsg.textContent = I18N.strings.loading_preview;
        loadingMsg.className = 'gather-preview__loading';
        previewResults.appendChild(loadingMsg);

        Trovato.fetchJson('/api/v1/gather/query', {
            method: 'POST',
            json: { definition: definition, display: display }
        })
            .then(function (response) {
                previewBtn.disabled = false;
                previewBtn.textContent = I18N.strings.load_preview;
                previewResults.innerHTML = '';
                renderPreviewResults(response || {});
            })
            .catch(function (err) {
                previewBtn.disabled = false;
                previewBtn.textContent = I18N.strings.load_preview;
                previewResults.innerHTML = '';
                showPreviewError(err.status
                    ? (err.body && err.body.message) || fillTemplate(I18N.strings.preview_failed, { status: err.status })
                    : I18N.strings.network_error);
            });
    }

    function renderPreviewResults(response) {
        var rows = response.rows || response.results || response.data || [];

        if (!rows.length) {
            var empty = document.createElement('p');
            empty.className = 'gather-preview__empty';
            empty.textContent = display.empty_text || I18N.strings.no_results_found;
            previewResults.appendChild(empty);
            return;
        }

        // Build an HTML table from the result rows
        var table = document.createElement('table');
        table.className = 'gather-preview__table';

        // Header row: extract keys from the first result
        var keys = Object.keys(rows[0]);
        var thead = document.createElement('thead');
        var headerRow = document.createElement('tr');
        keys.forEach(function (key) {
            var th = document.createElement('th');
            th.textContent = key;
            headerRow.appendChild(th);
        });
        thead.appendChild(headerRow);
        table.appendChild(thead);

        // Data rows
        var tbody = document.createElement('tbody');
        rows.forEach(function (row) {
            var tr = document.createElement('tr');
            keys.forEach(function (key) {
                var td = document.createElement('td');
                var val = row[key];
                // Safely render as text
                td.textContent = (val !== null && val !== undefined) ? String(val) : '';
                tr.appendChild(td);
            });
            tbody.appendChild(tr);
        });
        table.appendChild(tbody);

        previewResults.appendChild(table);

        // Row count summary
        if (response.total !== undefined) {
            var summary = document.createElement('p');
            summary.className = 'gather-preview__summary';
            summary.textContent = fillTemplate(I18N.strings.showing_results, { shown: rows.length, total: response.total });
            previewResults.appendChild(summary);
        }
    }

    function showPreviewError(message) {
        var err = document.createElement('div');
        err.className = 'gather-preview__error';
        err.textContent = message;
        previewResults.appendChild(err);
    }

    /**
     * Debounced preview — reserved for future auto-preview on change.
     * Currently only the manual button trigger is wired up.
     */
    function debouncedPreview() {
        if (previewTimer) clearTimeout(previewTimer);
        previewTimer = setTimeout(function () {
            loadPreview();
        }, 500);
    }

    // -------------------------------------------------------------------------
    // Form submit
    // -------------------------------------------------------------------------

    function bindFormSubmit() {
        var form = document.getElementById('gather-form');
        if (!form) return;

        form.addEventListener('submit', function (event) {
            // A fixed value spelled exactly like a contextual keyword
            // (B279): block the submit rather than silently storing a
            // filter that reads back as something the user did not intend.
            var problem = validateFiltersInDOM();
            if (problem) {
                event.preventDefault();
                problem.input.focus();
                return;
            }

            // Final sync before the form data is sent
            readFiltersFromDOM();
            readSortsFromDOM();
            readRelationshipsFromDOM();
            readIncludesFromDOM();
            syncToHiddenInputs();
        });
    }

    // -------------------------------------------------------------------------
    // Bootstrap
    // -------------------------------------------------------------------------

    if (document.readyState === 'loading') {
        document.addEventListener('DOMContentLoaded', init);
    } else {
        init();
    }

    // Expose for potential re-initialization after AJAX page loads
    window.initGatherBuilder = init;
})();
