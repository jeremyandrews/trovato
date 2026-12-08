// One-off capture for B409b: the AI switch page, its confirmation step, the
// admin banner, and the AI controls a visitor or editor loses while their
// feature is off. Runs axe (WCAG 2.2 A and AA) on the switch pages. Not part
// of `npm test`; run by hand against a seeded site with an AI provider, a
// chat tile, the Assistant on, and a scope registered (test_assistant_scope):
//
//   ITEM=<blog item id> CONFERENCE=<conference item id> node b409b-ai-switch.mjs
//   MODE=operator node b409b-ai-switch.mjs   # against a site with TROVATO_AI=off
//
// Needs B409B_BASE (default http://localhost:3409), B409B_USER and
// B409B_PASSWORD. Screenshots go to docs/screenshots/b409b/.
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const BASE = process.env.B409B_BASE || 'http://localhost:3409';
const USER = process.env.B409B_USER || 'gen_admin';
const PASSWORD = process.env.B409B_PASSWORD || '';
const ITEM = process.env.ITEM;
const CONFERENCE = process.env.CONFERENCE;
const MODE = process.env.MODE || 'site';
const OUT = process.env.B409B_OUT || fileURLToPath(new URL('../../docs/screenshots/b409b/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];

async function axe(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  for (const v of results.violations) {
    console.log(`  ${v.id}: ${v.help} (${v.nodes.length})`);
  }
  console.log(`axe ${label}: ${results.violations.length} violations`);
  if (results.violations.length) process.exitCode = 1;
}

async function shot(page, name, full = false) {
  await page.screenshot({ path: `${OUT}${name}.png`, fullPage: full });
  console.log(`wrote ${name}.png`);
}

async function signIn(page) {
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', USER);
  await page.fill('#password', PASSWORD);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);
}

/** Submit the form with id `form`, after filling `fields`, and wait. */
async function submit(page, form, fields = {}) {
  for (const [selector, value] of Object.entries(fields)) {
    await page.fill(selector, value);
  }
  await Promise.all([
    page.waitForLoadState('load'),
    page.click(`form#${form} button[type=submit]`),
  ]);
}

async function feature(page, name, off, reason = '') {
  await page.goto(`${BASE}/admin/system/ai`);
  if (off) {
    await submit(page, `ai_switch_feature_off_${name}`, { [`#reason-${name}`]: reason });
  } else {
    await submit(page, `ai_switch_feature_on_${name}`);
  }
}

async function main() {
  const browser = await chromium.launch();
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  await signIn(page);

  if (MODE === 'operator') {
    await page.goto(`${BASE}/admin/system/ai`);
    await axe(page, 'operator-off');
    await shot(page, '11-operator-off', true);
    await browser.close();
    return;
  }

  // Everything on.
  await page.goto(`${BASE}/admin/system/ai`);
  await axe(page, 'switch-page-all-on');
  await shot(page, '01-switch-page-all-on');
  await shot(page, '01-switch-page-all-on-full', true);
  await page.goto(`${BASE}/admin/content/${ITEM}/edit`);
  await shot(page, '02-item-edit-all-on');
  await page.goto(`${BASE}/item/${CONFERENCE}`);
  await shot(page, '03-public-item-all-on', true);

  // Writing and generation off: the AI Assist buttons go.
  await feature(page, 'generation', true, 'Legal is reviewing AI written copy before the spring launch');
  await shot(page, '04-switch-page-generation-off', true);
  await page.goto(`${BASE}/admin/content/${ITEM}/edit`);
  await shot(page, '05-item-edit-generation-off');
  // Visitors keep the chat while only generation is off.
  await page.goto(`${BASE}/item/${CONFERENCE}`);
  await shot(page, '05-public-item-generation-off', true);
  await feature(page, 'generation', false);

  // Visitor chat off: the chat tile goes.
  await feature(page, 'visitor_chat', true, 'Chat answers quoted an expired refund policy; retraining on the new one');
  await page.goto(`${BASE}/item/${CONFERENCE}`);
  await shot(page, '06-public-item-visitor-chat-off', true);
  // Editors keep their AI Assist buttons while only visitor chat is off.
  await page.goto(`${BASE}/admin/content/${ITEM}/edit`);
  await shot(page, '06-item-edit-visitor-chat-off');
  await feature(page, 'visitor_chat', false);

  // All AI off: the reason, the confirmation, then the banner everywhere.
  await page.goto(`${BASE}/admin/system/ai`);
  await submit(page, 'ai_switch_off_form', {
    '#reason': 'Provider incident: the Anthropic API is returning errors for some requests. Pausing all AI until their status page shows it resolved.',
  });
  await axe(page, 'confirm');
  await shot(page, '07-confirm-step');
  await submit(page, 'ai_switch_confirm_form');
  await axe(page, 'switch-page-emergency-off');
  await shot(page, '08-switch-page-emergency-off', true);
  await page.goto(`${BASE}/admin/content/${ITEM}/edit`);
  await shot(page, '09-item-edit-emergency-off');
  await page.goto(`${BASE}/admin/system/ai-chat`);
  await shot(page, '10-ai-chat-config-emergency-off');
  await page.goto(`${BASE}/item/${CONFERENCE}`);
  await shot(page, '10-public-item-emergency-off', true);

  // Back on.
  await page.goto(`${BASE}/admin/system/ai`);
  await submit(page, 'ai_switch_on_form');
  await browser.close();
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
