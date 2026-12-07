// B279e: screenshots of the gather builder's relationship rows, their
// conditions, and the "Table" select on a sort, against the seeded site's
// real items. Run by hand against a site seeded with `trovato generate`
// (scripts/seed-site.sh):
//
//   ADMIN_A11Y_PASSWORD=... node b279e-screenshots.mjs
//
// Needs ADMIN_A11Y_BASE (default http://localhost:3199), ADMIN_A11Y_USER
// (default gen_admin), ADMIN_A11Y_PASSWORD, DATABASE_URL and psql on PATH.
//
// A site's own follow table can only be made joinable by Rust that registers
// it at startup (`register_joinable_table`), so this site's joinable tables
// are the built in ones. `file_managed` stands in for the follow table: the
// script gives twelve of the site's authors one uploaded file each (real
// rows, fixed ids so a rerun changes nothing), and the feed lists the blog
// posts whose author has uploaded one.
import { execFileSync } from 'node:child_process';
import { chromium } from 'playwright';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const USER = process.env.ADMIN_A11Y_USER || 'gen_admin';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD;
const OUT = '../../docs/screenshots/B279e';

/** Run `sql` through psql. The connection comes from PG* variables, never the command line, so a failure cannot print the password. */
function psql(sql) {
  const url = new URL(process.env.DATABASE_URL);
  const env = {
    ...process.env,
    PGHOST: url.hostname,
    PGPORT: url.port || '5432',
    PGUSER: decodeURIComponent(url.username),
    PGPASSWORD: decodeURIComponent(url.password),
    PGDATABASE: url.pathname.slice(1),
  };
  try {
    return execFileSync('psql', ['-Atc', sql], { encoding: 'utf8', env });
  } catch (e) {
    throw new Error(`psql failed (status ${e.status})`);
  }
}

/** Twelve authors, each with one real uploaded file. */
function seedUploads() {
  psql(`INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed)
    SELECT md5('b279e-' || a.n)::uuid, a.author_id, 'upload-' || a.n || '.png',
           'public://b279e/upload-' || a.n || '.png', 'image/png', 1000 + a.n, 1, 1764547200 + a.n, 1764547200 + a.n
    FROM (SELECT author_id, row_number() OVER (ORDER BY author_id) n
          FROM (SELECT DISTINCT author_id FROM item) d) a WHERE a.n <= 12
    ON CONFLICT DO NOTHING`);
}

const FEED = {
  base_table: 'item',
  stage_aware: true,
  filters: [{ field: 'type', operator: 'equals', value: 'blog' }],
  relationships: [
    {
      name: 'has_file',
      join_type: 'inner',
      target_table: 'file_managed',
      mode: 'exists',
      local_field: 'author_id',
      foreign_field: 'owner_id',
      conditions: [
        { field: 'status', operator: 'equals', value: 1 },
        { field: 'filename', operator: 'starts_with', value: 'upload-' },
      ],
    },
  ],
  sorts: [{ field: 'created', direction: 'desc' }],
};

const SORTED = {
  ...FEED,
  relationships: [
    ...FEED.relationships,
    {
      name: 'newest',
      join_type: 'left',
      target_table: 'file_managed',
      local_field: 'author_id',
      foreign_field: 'owner_id',
    },
  ],
  sorts: [
    { field: 'created', direction: 'desc', table_alias: 'newest' },
    { field: 'created', direction: 'desc' },
  ],
};

async function createQuery(page, id, label, definition) {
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
      display_json: JSON.stringify({ format: 'list', items_per_page: 20 }),
    },
  });
  if (!response.ok()) throw new Error(`creating ${id} failed: ${await response.text()}`);
}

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

/** Show `select`'s options as an open list: a headless browser draws no native drop down. */
async function showOpen(select) {
  await select.evaluate((el) => {
    el.size = el.querySelectorAll('option, optgroup').length;
  });
  await select.focus();
  await select.scrollIntoViewIfNeeded();
}

async function main() {
  if (!PASSWORD) throw new Error('set ADMIN_A11Y_PASSWORD to the administrator password of the seeded site');
  seedUploads();
  const browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', USER);
  await page.fill('#password', PASSWORD);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);

  const feedId = 'b279e.feed_screenshot';
  const sortedId = 'b279e.sorted_screenshot';
  await deleteQueries(page, [feedId, sortedId]);
  await createQuery(page, feedId, 'Posts by authors with an upload', FEED);
  await createQuery(page, sortedId, 'Posts sorted through a joined table', SORTED);

  // 01: the feed in the builder, the relationship row beside its filters.
  await page.goto(`${BASE}/admin/gather/${feedId}/edit`);
  await page.locator('#filters-section').locator('xpath=..').screenshot({ path: `${OUT}/01-feed-in-the-builder.png` });

  // 02: the relationship row with its conditions open.
  await page.locator('.gather-block-row--relationship').first().scrollIntoViewIfNeeded();
  await page.locator('.gather-block-row--relationship').first().screenshot({
    path: `${OUT}/02-relationship-with-conditions.png`,
  });

  // 03: the "Table" select open on a sort.
  await page.goto(`${BASE}/admin/gather/${sortedId}/edit`);
  const table = page.locator('.gather-block-row--sort').first().locator('[data-role="table-alias"]');
  await showOpen(table);
  await page.locator('#sorts-section').screenshot({ path: `${OUT}/03-table-select-on-a-sort.png` });

  // 04: a full page of the feed, its preview listing real posts.
  await page.goto(`${BASE}/admin/gather/${feedId}/edit`);
  await page.locator('#preview-btn').click();
  await page.locator('#preview-results').locator('li, tr, a').first().waitFor({ timeout: 15000 });
  await page.screenshot({ path: `${OUT}/04-full-page.png`, fullPage: true });

  await deleteQueries(page, [feedId, sortedId]);
  await browser.close();
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
