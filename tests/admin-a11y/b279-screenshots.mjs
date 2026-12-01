// B279: screenshots of the gather builder against real, tagged content,
// never an empty state. Run by hand against a seeded site:
//
//   node b279-screenshots.mjs
//
// Needs a site seeded with `trovato generate` (scripts/seed-site.sh), and:
// ADMIN_A11Y_BASE (default http://localhost:3199), ADMIN_A11Y_USER (default
// gen_admin) and ADMIN_A11Y_PASSWORD (required, no default); DATABASE_URL
// for that site; TROVATO, the trovato binary (default
// ../../target/debug/trovato); and psql on PATH (keg only on macOS:
// /opt/homebrew/opt/libpq/bin).
//
// The generated site has tagged blog posts (the articles) but no recipes, so
// this script adds a Recipe content type (fixtures/b279/item_type.recipe.yml,
// through `trovato config import`) and six recipes carrying the posts' most
// used tags (through `trovato import`, fixed ids, so a rerun changes
// nothing). The builder's preview runs without an item or a URL, so
// "related recipes" and "other articles" (shots 01 and 02) show the builder
// only; shot 05 is a third gather, recipes carrying either of two tags, its
// preview listing the recipes it finds.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { chromium } from 'playwright';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const USER = process.env.ADMIN_A11Y_USER || 'gen_admin';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD;
const TROVATO = resolve(process.env.TROVATO || '../../target/debug/trovato');
// The trovato command reads templates and plugins relative to the checkout.
const CHECKOUT = resolve('../..');
const OUT = '../../docs/screenshots/B279';

/** One row per line of a psql query against DATABASE_URL. */
function psql(sql) {
  return execFileSync('psql', [process.env.DATABASE_URL, '-Atc', sql], { encoding: 'utf8' })
    .split('\n')
    .filter(Boolean);
}

/** The three tags the most seeded blog posts carry. */
function busiestTags() {
  return psql(`select t from item, jsonb_array_elements_text(fields->'field_tags') t
    where type = 'blog' group by t order by count(*) desc, t limit 3`);
}

/**
 * Add the Recipe content type and six recipes tagged with `tags`: two
 * sharing the first tag, one with the first and second, one with the
 * second, two with the third. Returns nothing; throws when an import fails.
 */
function addRecipes(tags) {
  execFileSync(TROVATO, ['config', 'import', resolve('fixtures/b279')], { stdio: 'inherit', cwd: CHECKOUT });
  const [author] = psql(`select id from users where name = '${USER.replace(/'/g, "''")}'`);
  const [a, b, c] = tags;
  const recipes = [
    ['Lemon risotto', [a]],
    ['Herb frittata', [a]],
    ['Roast squash soup', [a, b]],
    ['Chickpea stew', [b]],
    ['Plum galette', [c]],
    ['Almond biscotti', [c]],
  ];
  const lines = recipes.map(([title, recipeTags], n) =>
    JSON.stringify({
      type: 'item',
      id: `0193a5a0-0000-7000-8000-00000000b27${n}`,
      item_type: 'recipe',
      title,
      author_id: author,
      created: 1764547200 + n * 3600,
      changed: 1764547200 + n * 3600,
      fields: { field_tags: recipeTags },
    }),
  );
  const dir = mkdtempSync(join(tmpdir(), 'b279-recipes-'));
  const file = join(dir, 'recipes.ndjson');
  writeFileSync(file, `${lines.join('\n')}\n`);
  execFileSync(TROVATO, ['import', file], { stdio: 'inherit', cwd: CHECKOUT });
}

async function createQuery(page, id, label, filters) {
  const definition = {
    base_table: 'item',
    stage_aware: true,
    filters,
  };
  const display = { format: 'list', items_per_page: 20 };
  await page.goto(`${BASE}/admin/gather/create`);
  const csrfToken = await page.locator('#gather-form input[name=_token]').inputValue();
  const formBuildId = await page.locator('#gather-form input[name=_form_build_id]').inputValue();
  const response = await page.request.post(`${BASE}/admin/gather/create`, {
    form: {
      _token: csrfToken,
      _form_build_id: formBuildId,
      query_id: id,
      label,
      description: '',
      definition_json: JSON.stringify(definition),
      display_json: JSON.stringify(display),
    },
  });
  if (!response.ok()) throw new Error(`creating ${id} failed: ${await response.text()}`);
}

/** Delete each gather in `ids` that exists, through its delete form. */
async function deleteQueries(page, ids) {
  for (const id of ids) {
    const response = await page.goto(`${BASE}/admin/gather/${id}/delete`);
    if (!response || !response.ok()) continue;
    await Promise.all([
      page.waitForURL((u) => !u.pathname.endsWith('/delete')),
      page.locator('main form [type=submit]').first().click(),
    ]);
  }
}

/**
 * Show `select`'s options as an open list. A headless browser draws no
 * native drop down, so the shot lists every option (option groups too) in
 * place, scrolled into view, the current one highlighted.
 */
async function showOpen(select) {
  await select.evaluate((el) => {
    el.size = el.querySelectorAll('option, optgroup').length;
  });
  await select.focus();
  await select.scrollIntoViewIfNeeded();
}

/** Put `select` back as a drop down after [`showOpen`]. */
async function showClosed(select) {
  await select.evaluate((el) => {
    el.size = 0;
  });
}

/** Press "Load preview" and wait until it has listed results. */
async function loadPreview(page) {
  await page.locator('#preview-btn').click();
  await page.locator('#preview-results').locator('li, tr, a').first().waitFor({ timeout: 15000 });
}

async function main() {
  if (!PASSWORD) throw new Error('set ADMIN_A11Y_PASSWORD to the administrator password of the seeded site');
  const tags = busiestTags();
  addRecipes(tags);

  const browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });

  // Sign in.
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', USER);
  await page.fill('#password', PASSWORD);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);

  const otherArticlesId = 'b279.other_articles_screenshot';
  const relatedRecipesId = 'b279.related_recipes_screenshot';
  const taggedRecipesId = 'b279.tagged_recipes_screenshot';
  const ids = [otherArticlesId, relatedRecipesId, taggedRecipesId];
  // Left behind by an earlier run that stopped part way: remove them first.
  await deleteQueries(page, ids);
  await createQuery(page, otherArticlesId, 'Other articles', [
    { field: 'type', operator: 'equals', value: 'blog' },
    { field: 'id', operator: 'not_equals', value: 'current_item' },
  ]);
  await createQuery(page, relatedRecipesId, 'Related recipes', [
    { field: 'type', operator: 'equals', value: 'recipe' },
    { field: 'id', operator: 'not_equals', value: 'current_item' },
    { field: 'fields.field_tags', operator: 'has_any_tag', value: { current_item_field: 'field_tags' } },
  ]);

  await createQuery(page, taggedRecipesId, 'Recipes with either tag', [
    { field: 'type', operator: 'equals', value: 'recipe' },
    { field: 'fields.field_tags', operator: 'has_any_tag', value: tags.slice(0, 2) },
  ]);

  // 01: the "Related recipes" gather, its tag filter showing "Has any of
  // these tags" and "A field of this item: field_tags".
  await page.goto(`${BASE}/admin/gather/${relatedRecipesId}/edit`);
  await page.screenshot({ path: `${OUT}/01-related-recipes.png`, fullPage: true });
  console.log('Saved 01-related-recipes.png');

  // 02: the "Other articles" gather.
  await page.goto(`${BASE}/admin/gather/${otherArticlesId}/edit`);
  await page.screenshot({ path: `${OUT}/02-other-articles.png`, fullPage: true });
  console.log('Saved 02-other-articles.png');

  // 03: the operator menu open, on the tag filter row.
  await page.goto(`${BASE}/admin/gather/${relatedRecipesId}/edit`);
  const tagRow = page.locator('.gather-block-row--filter').nth(2);
  const operatorSelect = tagRow.locator('select').nth(0);
  await showOpen(operatorSelect);
  await page.screenshot({ path: `${OUT}/03-operator-menu-open.png` });
  console.log('Saved 03-operator-menu-open.png');
  await showClosed(operatorSelect);

  // 04: the value source menu open, on the same row.
  const sourceSelect = tagRow.locator('select').nth(1);
  await showOpen(sourceSelect);
  await page.screenshot({ path: `${OUT}/04-value-source-menu-open.png` });
  console.log('Saved 04-value-source-menu-open.png');
  await showClosed(sourceSelect);

  // 05: a full page shot of the builder on "Recipes with either tag", its
  // preview listing the four recipes carrying either tag.
  await page.goto(`${BASE}/admin/gather/${taggedRecipesId}/edit`);
  await loadPreview(page);
  await page.screenshot({ path: `${OUT}/05-full-page.png`, fullPage: true });
  console.log('Saved 05-full-page.png');

  // Clean up the two gathers this script created.
  await deleteQueries(page, ids);

  await browser.close();
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
