// B279: the gather builder (static/js/gather-builder.js) offers every
// operator the gather engine accepts and reads every filter value shape
// (fixed, list, and each contextual spelling) back into its controls, so
// opening a gather and pressing Save without touching anything leaves its
// stored definition unchanged. That mapping is client-side JS and cannot be
// reached from a Rust test (crates/kernel/tests/gather_builder_value_roundtrip_test.rs
// covers the server side: an untouched save posting the exact JSON the
// browser would echo back). This spec is the one that actually runs the
// script.
//
// The first test stores a gather through the real create form (never a
// direct API or database write), saves it through the builder and deletes
// it, so the whole round trip runs once. The others only need the script:
// they serve their definition to the create page and capture what Save
// submits, writing nothing. Form posts are rate limited per address, and
// every spec in this harness shares that budget (fixtures/limits).
import { test, expect } from '@playwright/test';
import { useProjectLanguage } from './helpers.mjs';

useProjectLanguage(test);

let csrfToken;
let formBuildId;

test.beforeEach(async ({ page }) => {
  await page.goto('/admin/gather/create');
  csrfToken = await page.locator('#gather-form input[name=_token]').inputValue();
  formBuildId = await page.locator('#gather-form input[name=_form_build_id]').inputValue();
});

/** Create a gather query by posting `definition`/`display` straight to the
 * create form, the way a config import or an older builder would: this
 * fixture's state is never itself run through `gather-builder.js`, so the
 * test exercises exactly the load-then-save path, not the create path. */
async function createQuery(page, id, definition, display) {
  const response = await page.request.post('/admin/gather/create', {
    form: {
      _token: csrfToken,
      _form_build_id: formBuildId,
      query_id: id,
      label: 'B279 gather builder spec',
      description: '',
      definition_json: JSON.stringify(definition),
      display_json: JSON.stringify(display || { format: 'table' }),
    },
  });
  expect(response.ok(), await response.text()).toBe(true);
}

async function getDefinition(page, id) {
  const response = await page.request.get(`/api/v1/query/${id}`);
  expect(response.ok(), await response.text()).toBe(true);
  const body = await response.json();
  return body.definition;
}

/** Delete the query through its confirmation form, as an admin would. */
async function deleteQuery(page, id) {
  await page.goto(`/admin/gather/${id}/delete`);
  await Promise.all([
    page.waitForURL('**/admin/gather'),
    page.locator('#gather_delete_form [type=submit]').click(),
  ]);
}

/** Escape `text` for a double quoted HTML attribute. */
function escapeAttribute(text) {
  return text.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

/**
 * Open the builder on `definition` without storing anything: the create
 * page is served with `definition` in its definition_json input, exactly as
 * the server renders a stored one, and Save is captured instead of sent.
 * `definition` is an object, or JSON text served exactly as written. Returns
 * a function giving the submitted definition_json, parsed, or `undefined`
 * when nothing was submitted; its `raw()` gives the submitted text.
 */
async function openBuilderWith(page, definition) {
  let submitted;
  await page.route('**/admin/gather/create', async (route) => {
    if (route.request().method() === 'POST') {
      submitted = new URLSearchParams(route.request().postData() || '');
      await route.fulfill({ status: 200, contentType: 'text/html', body: '<!doctype html><title>captured</title>' });
      return;
    }
    const response = await route.fetch();
    const html = await response.text();
    const json = escapeAttribute(typeof definition === 'string' ? definition : JSON.stringify(definition));
    const served = html.replace(/<input\b[^>]*\bname="definition_json"[^>]*>/, (tag) =>
      tag.replace(/\bvalue="[^"]*"/, () => `value="${json}"`),
    );
    expect(served, 'the create page has a definition_json input').not.toBe(html);
    await route.fulfill({ response, body: served });
  });
  await page.goto('/admin/gather/create');
  const parsed = () => (submitted ? JSON.parse(submitted.get('definition_json')) : undefined);
  parsed.raw = () => (submitted ? submitted.get('definition_json') : undefined);
  return parsed;
}

/** Press Save and wait for the captured submission. */
async function save(page) {
  await Promise.all([
    page.waitForResponse((r) => r.url().endsWith('/admin/gather/create') && r.request().method() === 'POST'),
    page.locator('#gather-form [type=submit]').click(),
  ]);
}

/** `filters` as a whole definition, every key the builder writes present. */
function wholeDefinition(filters, extra) {
  return {
    base_table: 'item',
    stage_aware: true,
    fields: [],
    filters,
    sorts: [],
    relationships: [],
    includes: {},
    ...extra,
  };
}

function uniqueId(marker) {
  return `b279.spec_${marker}_${Date.now()}_${Math.floor(Math.random() * 1e6)}`;
}

// One filter per operator the engine accepts, and per `FilterValue` shape:
// fixed scalars of every JSON type, lists, every contextual spelling, and an
// exposed filter with a label and a non-default widget (none of which the
// builder has a control for, so they must come through unchanged too).
const EVERY_SHAPE_FILTERS = [
  { field: 'title', operator: 'equals', value: 'hello' },
  { field: 'title', operator: 'not_equals', value: 42 },
  { field: 'title', operator: 'contains', value: 'foo' },
  { field: 'title', operator: 'starts_with', value: 'bar' },
  { field: 'title', operator: 'ends_with', value: 'baz' },
  { field: 'created', operator: 'greater_than', value: 1000 },
  { field: 'fields.score', operator: 'less_than', value: 3.5 },
  { field: 'fields.published_date', operator: 'greater_or_equal', value: '2024-01-01' },
  { field: 'fields.active', operator: 'less_or_equal', value: true },
  { field: 'title', operator: 'in', value: ['a', 'b'] },
  { field: 'created', operator: 'not_in', value: [1, 2, 3] },
  { field: 'fields.summary', operator: 'is_null', value: null },
  { field: 'fields.summary', operator: 'is_not_null', value: null },
  { field: 'fields.tags', operator: 'has_tag', value: '11111111-1111-1111-1111-111111111111' },
  {
    field: 'fields.tags',
    operator: 'has_any_tag',
    value: ['11111111-1111-1111-1111-111111111111', '22222222-2222-2222-2222-222222222222'],
  },
  { field: 'fields.tags', operator: 'has_all_tags', value: ['11111111-1111-1111-1111-111111111111'] },
  { field: 'fields.tags', operator: 'has_tag_or_descendants', value: '11111111-1111-1111-1111-111111111111' },
  { field: 'title', operator: 'full_text_search', value: 'search terms' },
  { field: 'title', operator: 'semantic_similarity', value: 'find similar items' },
  { field: 'fields.category', operator: { custom: 'category_tag' }, value: 'whatever a plugin wants' },
  { field: 'author_id', operator: 'equals', value: 'current_user' },
  { field: 'created', operator: 'greater_than', value: 'current_time' },
  { field: 'fields.published_date', operator: 'greater_or_equal', value: 'current_date' },
  { field: 'fields.category', operator: 'equals', value: { url_arg: 'cat' } },
  { field: 'id', operator: 'not_equals', value: 'current_item' },
  { field: 'fields.tags', operator: 'has_any_tag', value: { current_item_field: 'tags' } },
  {
    field: 'fields.region',
    operator: 'equals',
    value: '1',
    exposed: true,
    exposed_label: 'Region',
    widget: { type: 'boolean' },
  },
];

test('opening a gather and pressing Save without touching anything leaves every operator and value shape unchanged', async ({
  page,
}) => {
  const id = uniqueId('everyshape');
  const definition = { base_table: 'item', stage_aware: true, filters: EVERY_SHAPE_FILTERS };
  await createQuery(page, id, definition);
  const before = await getDefinition(page, id);

  await page.goto(`/admin/gather/${id}/edit`);
  // Every filter row rendered, none left the default (B279's original bug:
  // an operator missing from the menu silently became "Equals").
  const rows = page.locator('.gather-block-row--filter');
  await expect(rows).toHaveCount(EVERY_SHAPE_FILTERS.length);

  await Promise.all([page.waitForURL('**/admin/gather'), page.locator('#gather-form [type=submit]').click()]);

  const after = await getDefinition(page, id);
  await deleteQuery(page, id);

  expect(after).toEqual(before);
});

test('the value source select shows a field of this item for current_item_field, and This item (id) for current_item', async ({
  page,
}) => {
  const definition = wholeDefinition([
    { field: 'id', operator: 'not_equals', value: 'current_item' },
    { field: 'fields.tags', operator: 'has_any_tag', value: { current_item_field: 'field_tags' } },
  ]);
  const submitted = await openBuilderWith(page, definition);

  const rows = page.locator('.gather-block-row--filter');
  await expect(rows).toHaveCount(2);

  const firstSource = rows.nth(0).locator('select').nth(1);
  await expect(firstSource).toHaveValue('current_item');

  const secondSource = rows.nth(1).locator('select').nth(1);
  await expect(secondSource).toHaveValue('current_item_field');
  const fieldInput = rows.nth(1).locator('[data-role="value-item-field"]');
  await expect(fieldInput).toHaveValue('field_tags');
  await expect(fieldInput).toBeVisible();

  // Nothing touched: Save submits both filters unchanged.
  await save(page);
  expect(submitted()).toEqual(definition);
});

test('a fixed value spelled exactly like a contextual keyword is refused, not silently stored as contextual', async ({
  page,
}) => {
  const submitted = await openBuilderWith(page, wholeDefinition([{ field: 'title', operator: 'equals', value: 'placeholder' }]));

  const row = page.locator('.gather-block-row--filter').first();
  await row.locator('[data-role="value-fixed"]').fill('current_user');

  await page.locator('#gather-form [type=submit]').click();
  // Blocked client-side: still on the page, with a visible error, and
  // nothing submitted.
  await expect(row.locator('.gather-filter-row__error')).toBeVisible();
  await expect(page).toHaveURL(/\/admin\/gather\/create$/);
  expect(submitted()).toBeUndefined();
});

test('an operator the builder cannot show (a plugin\'s custom operator) is read only and kept verbatim', async ({
  page,
}) => {
  const definition = wholeDefinition([
    { field: 'fields.category', operator: { custom: 'category_tag' }, value: 'news' },
  ]);
  const submitted = await openBuilderWith(page, definition);

  const row = page.locator('.gather-block-row--filter').first();
  await expect(row).toHaveClass(/gather-filter-row--unknown/);
  await expect(row.locator('select').first()).toBeDisabled();
  await expect(row.locator('.gather-filter-row__hint')).toBeVisible();

  await save(page);
  expect(submitted()).toEqual(definition);
});

// B279c: every filter, sort, relationship and include row remembers the
// object it was loaded from and writes it back with only the keys its
// controls own replaced. The keys below are ones the builder has no control
// for (some newer than the engine on this branch), so the server's types
// may not keep them yet: the test serves them to the page directly and
// asserts on the definition_json the builder submits, never on what is
// stored.
const DEFINITION_WITH_UNSHOWN_KEYS = {
  base_table: 'item',
  stage_aware: true,
  fields: [],
  filters: [
    { field: 'title', operator: 'equals', value: 'hello', table_alias: 'n' },
    { field: 'fields.summary', operator: 'is_null' },
    {
      field: 'fields.tags',
      operator: 'has_any_tag',
      value: { current_item_field: 'field_tags' },
      table_alias: 't',
      later_key: { kept: [1, 2] },
    },
    { field: 'fields.tags', operator: 'exists', table_alias: 't' },
    { field: 'fields.tags', operator: 'not_exists', value: null },
    { field: 'fields.category', operator: { custom: 'category_tag' }, value: 'news', table_alias: 'c' },
  ],
  sorts: [
    { field: 'created', direction: 'desc', table_alias: 'n' },
    { field: 'title', direction: 'asc', nulls: 'last' },
  ],
  relationships: [
    {
      name: 'author',
      join_type: 'left',
      target_table: 'users',
      local_field: 'author_id',
      foreign_field: 'id',
      mode: 'exists',
      conditions: [{ field: 'status', operator: 'equals', value: 1 }],
      local_table: 'item',
    },
  ],
  includes: {
    comments: {
      definition: {
        base_table: 'comment',
        filters: [{ field: 'status', operator: 'equals', value: 1 }],
        sorts: [{ field: 'created', direction: 'asc' }],
      },
      parent_field: 'id',
      child_field: 'item_id',
      singular: false,
      display: { items_per_page: 5, format: 'list' },
    },
  },
};

test('Save with nothing edited submits every filter, sort, relationship and include key the builder does not show', async ({
  page,
}) => {
  const submitted = await openBuilderWith(page, DEFINITION_WITH_UNSHOWN_KEYS);
  await expect(page.locator('#filters-container .gather-block-row--filter')).toHaveCount(DEFINITION_WITH_UNSHOWN_KEYS.filters.length);
  await expect(page.locator('.gather-block-row--sort')).toHaveCount(DEFINITION_WITH_UNSHOWN_KEYS.sorts.length);
  await expect(page.locator('.gather-block-row--relationship')).toHaveCount(1);

  await save(page);
  expect(submitted(), 'the form was submitted').toEqual(DEFINITION_WITH_UNSHOWN_KEYS);
});

/** The filter row at `index`: its field, operator and value source controls. */
function filterRow(page, index) {
  const row = page.locator('#filters-container .gather-block-row--filter').nth(index);
  return {
    row,
    field: row.locator('[data-role="field-name"]'),
    operator: row.locator('select').nth(0),
    source: row.locator('select').nth(1),
    fixed: row.locator('[data-role="value-fixed"]'),
    list: row.locator('[data-role="value-list"]'),
    itemField: row.locator('[data-role="value-item-field"]'),
    urlArg: row.locator('[data-role="value-url-arg"]'),
    error: row.locator('.gather-filter-row__error'),
  };
}

test('a new filter takes its value from a field of this item or a URL argument once that source is chosen', async ({
  page,
}) => {
  const submitted = await openBuilderWith(page, wholeDefinition([]));

  await page.locator('#add-filter').click();
  const tags = filterRow(page, 0);
  await tags.field.fill('fields.field_tags');
  await tags.operator.selectOption('has_any_tag');
  await tags.source.selectOption('current_item_field');
  await expect(tags.itemField).toBeVisible();
  await expect(tags.list).toBeHidden();
  await tags.itemField.fill('field_tags');

  await page.locator('#add-filter').click();
  const category = filterRow(page, 1);
  await category.field.fill('fields.field_category');
  await category.source.selectOption('url_arg');
  await expect(category.urlArg).toBeVisible();
  await expect(category.fixed).toBeHidden();
  await category.urlArg.fill('cat');

  await save(page);
  expect(submitted().filters).toEqual([
    { field: 'fields.field_tags', operator: 'has_any_tag', value: { current_item_field: 'field_tags' } },
    { field: 'fields.field_category', operator: 'equals', value: { url_arg: 'cat' } },
  ]);
});

test('moving between a single value and a list operator saves the value the box shows', async ({ page }) => {
  const submitted = await openBuilderWith(page, wholeDefinition([{ field: 'title', operator: 'equals', value: 'a,b' }]));

  const loaded = filterRow(page, 0);
  await loaded.operator.selectOption('in');
  await expect(loaded.list).toHaveValue('a\nb');

  await page.locator('#add-filter').click();
  const typed = filterRow(page, 1);
  await typed.field.fill('title');
  await typed.fixed.fill('x, y');
  await typed.operator.selectOption('not_in');
  await expect(typed.list).toHaveValue('x\ny');

  await save(page);
  expect(submitted().filters).toEqual([
    { field: 'title', operator: 'in', value: ['a', 'b'] },
    { field: 'title', operator: 'not_in', value: ['x', 'y'] },
  ]);
});

test('stored values that only look contextual save untouched, and a typed one that reads as contextual is refused', async ({
  page,
}) => {
  const definition = wholeDefinition([
    { field: 'title', operator: 'equals', value: ' current_user ' },
    { field: 'author_id', operator: 'in', value: ['current_user', 'x'] },
  ]);
  const submitted = await openBuilderWith(page, definition);
  await save(page);
  expect(submitted()).toEqual(definition);

  const again = await openBuilderWith(page, wholeDefinition([{ field: 'title', operator: 'equals', value: 'placeholder' }]));
  const row = filterRow(page, 0);
  await row.fixed.fill('current_item.fields.field_tags');
  await page.locator('#gather-form [type=submit]').click();
  await expect(row.error).toBeVisible();
  expect(again()).toBeUndefined();
});

test('an integer too large for a JavaScript number saves untouched as written', async ({ page }) => {
  const text =
    '{"base_table":"item","stage_aware":true,"fields":[],"filters":[{"field":"fields.big","operator":"equals","value":9007199254740993}],"sorts":[],"relationships":[],"includes":{}}';
  const submitted = await openBuilderWith(page, text);
  await expect(filterRow(page, 0).fixed).toHaveValue('9007199254740993');
  await save(page);
  expect(submitted.raw()).toContain('"value":9007199254740993');
});

test('an operator that works only on items is refused after the base table changes', async ({ page }) => {
  const submitted = await openBuilderWith(
    page,
    wholeDefinition([{ field: 'title', operator: 'semantic_similarity', value: 'find similar items' }]),
  );
  await page.locator('#base_table').selectOption('users');
  await page.locator('#gather-form [type=submit]').click();
  await expect(filterRow(page, 0).error).toBeVisible();
  expect(submitted()).toBeUndefined();
});

test('a known operator with a value shape the builder cannot show is read only and shows the value', async ({ page }) => {
  const definition = wholeDefinition([{ field: 'title', operator: 'equals', value: { newer_source: 'x' } }]);
  const submitted = await openBuilderWith(page, definition);
  const row = filterRow(page, 0);
  await expect(row.row).toHaveClass(/gather-filter-row--unknown/);
  await expect(row.operator).toBeDisabled();
  await expect(row.fixed).toHaveValue('{"newer_source":"x"}');
  await save(page);
  expect(submitted()).toEqual(definition);
});

// B279e: relationships in "only when a matching row exists" mode, their
// conditions, and the "exists" filter that names one.
test('a relationship that needs a matching row, with a current user condition and an exists filter, saves and reads back', async ({
  page,
}) => {
  // The real create page and the real route: nothing is intercepted, so the
  // browser's own serialization, the server's validation and the stored
  // definition are all exercised.
  const id = uniqueId('relsave');
  await page.goto('/admin/gather/create');
  await page.locator('[name=query_id]').fill(id);
  await page.locator('[name=label]').fill('B279e related tables spec');

  // The relationship row: name, kind, table (a select of the joinable tables).
  await page.locator('#add-relationship').click();
  const rel = page.locator('.gather-block-row--relationship').first();
  await rel.locator('[data-role="rel-name"]').fill('mine');
  await rel.locator('[data-role="rel-mode"]').selectOption('exists');
  await rel.locator('[data-role="rel-target"]').selectOption('file_managed');
  await rel.locator('[data-role="rel-local-field"]').fill('author_id');
  await rel.locator('[data-role="rel-foreign-field"]').fill('owner_id');

  // Its condition: owner_id equals the current user.
  await rel.locator('[data-role="add-condition"]').click();
  const condition = rel.locator('.gather-block-row--filter').first();
  await condition.locator('[data-role="field-name"]').fill('owner_id');
  await condition.locator('select').nth(1).selectOption('current_user');

  // An exists filter on it: offered now that an exists relationship exists.
  await page.locator('#add-filter').click();
  const filter = filterRow(page, 0);
  await filter.operator.selectOption('exists');
  await filter.row.locator('[data-role="exists-alias"]').selectOption('mine');
  await expect(filter.field).toBeHidden();

  await Promise.all([page.waitForURL('**/admin/gather'), page.locator('#gather-form [type=submit]').click()]);

  // Reload the saved gather's edit page: the controls show what was saved.
  const saved = await getDefinition(page, id);
  // (The server adds its own defaults, such as `exposed`, to what it stores.)
  expect(saved.relationships).toMatchObject([
    {
      name: 'mine',
      join_type: 'inner',
      target_table: 'file_managed',
      local_field: 'author_id',
      foreign_field: 'owner_id',
      mode: 'exists',
      conditions: [{ field: 'owner_id', operator: 'equals', value: 'current_user' }],
    },
  ]);
  expect(saved.filters).toMatchObject([{ field: 'mine', operator: 'exists' }]);

  await page.goto(`/admin/gather/${id}/edit`);
  const again = page.locator('.gather-block-row--relationship').first();
  await expect(again.locator('[data-role="rel-name"]')).toHaveValue('mine');
  await expect(again.locator('[data-role="rel-mode"]')).toHaveValue('exists');
  await expect(again.locator('[data-role="rel-target"]')).toHaveValue('file_managed');
  await expect(again.locator('[data-role="rel-local-table"]')).toHaveValue('');
  const reloaded = again.locator('.gather-block-row--filter').first();
  await expect(reloaded.locator('[data-role="field-name"]')).toHaveValue('owner_id');
  await expect(reloaded.locator('select').nth(1)).toHaveValue('current_user');
  const existsFilter = filterRow(page, 0);
  await expect(existsFilter.operator).toHaveValue('exists');
  await expect(existsFilter.row.locator('[data-role="exists-alias"]')).toHaveValue('mine');

  // Saving again changes nothing.
  await Promise.all([page.waitForURL('**/admin/gather'), page.locator('#gather-form [type=submit]').click()]);
  const resaved = await getDefinition(page, id);
  await deleteQuery(page, id);
  expect(resaved).toEqual(saved);
});

test('a filter on a joined table that becomes an exists test writes no table_alias, and only top level exists relationships are offered', async ({
  page,
}) => {
  const submitted = await openBuilderWith(
    page,
    wholeDefinition([{ field: 'n', operator: 'greater_than', value: 0, table_alias: 'cnt' }], {
      relationships: [
        { name: 'cnt', join_type: 'left', target_table: 'category_tag', local_field: 'id', foreign_field: 'id' },
        { name: 'e1', join_type: 'inner', target_table: 'file_managed', local_field: 'author_id', foreign_field: 'owner_id', mode: 'exists' },
        { name: 'e2', join_type: 'inner', target_table: 'file_managed', local_field: 'id', foreign_field: 'owner_id', mode: 'exists', local_table: 'e1' },
      ],
    }),
  );
  const row = filterRow(page, 0);
  // A related table offers column comparisons only.
  await expect(row.operator.locator('option[value="has_tag"]')).toHaveCount(0);
  await row.operator.selectOption('exists');
  await expect(row.row.locator('[data-role="exists-alias"] option')).toHaveText(['e1']);
  await save(page);
  expect(submitted().filters).toEqual([{ field: 'e1', operator: 'exists', value: null }]);
});

test('a filter and a sort read a joined table through its Table select, and the base table writes no table_alias', async ({
  page,
}) => {
  const definition = wholeDefinition(
    [{ field: 'n', operator: 'greater_than', value: 0, table_alias: 'cnt' }],
    {
      relationships: [
        { name: 'cnt', join_type: 'left', target_table: 'category_tag', local_field: 'id', foreign_field: 'id' },
      ],
      sorts: [
        { field: 'n', direction: 'desc', table_alias: 'cnt' },
        { field: 'created', direction: 'desc' },
      ],
    },
  );
  const submitted = await openBuilderWith(page, definition);
  const sorts = page.locator('.gather-block-row--sort');
  await expect(sorts.nth(0).locator('[data-role="table-alias"]')).toHaveValue('cnt');
  await expect(sorts.nth(1).locator('[data-role="table-alias"]')).toHaveValue('');
  await expect(filterRow(page, 0).row.locator('[data-role="table-alias"]')).toHaveValue('cnt');

  // Renaming the relationship carries the selections with it.
  await page.locator('[data-role="rel-name"]').fill('total');
  await expect(sorts.nth(0).locator('[data-role="table-alias"]')).toHaveValue('total');
  // Moving a sort to the base table drops the key.
  await sorts.nth(0).locator('[data-role="table-alias"]').selectOption('');
  // A new sort by the joined table's count writes the alias.
  await page.locator('#add-sort').click();
  await sorts.nth(2).locator('[data-role="field-name"]').fill('n');
  await sorts.nth(2).locator('[data-role="table-alias"]').selectOption('total');
  await save(page);
  expect(submitted().sorts).toEqual([
    { field: 'n', direction: 'desc' },
    { field: 'created', direction: 'desc' },
    { field: 'n', direction: 'asc', table_alias: 'total' },
  ]);
  expect(submitted().filters[0].table_alias).toBe('total');
});

test('Add relationship is turned off, with a hint, when every relationship is used, and back on when one is removed', async ({ page }) => {
  const make = (n, mode) => ({
    name: `${mode}${n}`,
    join_type: 'inner',
    target_table: 'category_tag',
    local_field: 'id',
    foreign_field: 'id',
    ...(mode === 'exists' ? { mode } : {}),
  });
  const joins = [1, 2, 3].map((n) => make(n, 'j'));
  const exists = [1, 2, 3, 4, 5, 6, 7, 8].map((n) => make(n, 'exists'));
  await openBuilderWith(page, wholeDefinition([], { relationships: [...joins, ...exists.slice(0, 7)] }));
  // Joins are used up; the next relationship can only be the other kind.
  await expect(page.locator('#add-relationship')).toBeEnabled();
  await page.locator('#add-relationship').click();
  await expect(page.locator('[data-role="rel-mode"]').last()).toHaveValue('exists');
  await expect(page.locator('[data-role="rel-mode"]').last().locator('option[value="join"]')).toBeDisabled();
  // Every relationship is used: Add is off and says why.
  await expect(page.locator('#add-relationship')).toBeDisabled();
  await expect(page.locator('#relationship-limit-hint')).toBeVisible();
  await expect(page.locator('#relationship-limit-hint')).not.toHaveText('');
  // Removing one turns it back on.
  await page.locator('.gather-block-row--relationship').last().locator('.gather-block-row__remove').click();
  await expect(page.locator('#add-relationship')).toBeEnabled();
  await expect(page.locator('#relationship-limit-hint')).toBeHidden();
});

test('a relationship that stops being a join leaves the Table menus, and a chain cannot be moved under a deeper one', async ({
  page,
}) => {
  const rel = (name, extra) => ({
    name,
    join_type: 'inner',
    target_table: 'file_managed',
    local_field: 'author_id',
    foreign_field: 'owner_id',
    ...extra,
  });
  const submitted = await openBuilderWith(
    page,
    wholeDefinition([], {
      relationships: [
        rel('a', { mode: 'exists' }),
        rel('b', { mode: 'exists', local_table: 'a' }),
        rel('c', { mode: 'exists', local_table: 'b' }),
        rel('d', { mode: 'exists' }),
        rel('j'),
      ],
      sorts: [{ field: 'created', direction: 'desc', table_alias: 'j' }],
    }),
  );
  // Moving `a` under `d` would make a chain of four.
  const rows = page.locator('.gather-block-row--relationship');
  await expect(rows.nth(0).locator('[data-role="rel-local-table"] option[value="d"]')).toBeDisabled();
  // `j` stops being a join: the sort's Table menu no longer offers it.
  await rows.nth(4).locator('[data-role="rel-mode"]').selectOption('exists');
  const sortTable = page.locator('.gather-block-row--sort [data-role="table-alias"]').first();
  await expect(sortTable.locator('option[value="j"]')).toHaveCount(0);
  await save(page);
  expect(submitted().sorts).toEqual([{ field: 'created', direction: 'desc' }]);
});
